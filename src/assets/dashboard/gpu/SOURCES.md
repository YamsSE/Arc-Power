# Dashboard GPU portrait sources

Raster portraits in this directory are product, reference-card, or
processor-package imagery. The D270 portrait is a transparent-background edit
of a model image supplied by the user; the dashboard does not alter the
artwork.

The shared dashboard slot is `300px × 180px` with `object-fit: contain`. This
keeps every portrait in the same layout box while preserving the real aspect
ratio of each model instead of stretching a card to fit.

Portraits are stored as lossless WebP, re-encoded from the same source PNGs at identical pixel dimensions; no resampling, recolour, crop, or sharpening was applied, and pixels were verified identical.

## Intel Arc

- `intel-gpu-d270.webp` — Intel GPU D270 / Crescent Island model image supplied
  by the user, edited to remove its white background. Intel identifies the
  D270 as an inference-optimized data center GPU:
  <https://www.intel.com/content/www/us/en/products/details/discrete-gpus/data-center-gpu/d-series.html>.

- `intel-arc-a750.webp` — Intel Arc A750 Limited Edition reference supplied in
  the user's design reference; transparent background and empty margins were
  normalized only.
- `intel-arc-a770.webp` — Intel Arc A770 Limited Edition reference used by the
  dashboard concept; model identity is corroborated by Intel's Arc A-series
  product family: <https://www.intel.com/content/www/us/en/products/details/discrete-gpus/arc/desktop/a-series.html>.
- `intel-arc-b580.webp` — Intel Arc B580 Limited Edition reference; model
  identity and reference-card dimensions are documented by Intel:
  <https://www.intel.com/content/www/us/en/products/sku/241598/intel-arc-b580-graphics/specifications.html>.
- `intel-arc-a310-a380-reference.webp` — compact Arc A310/A380 reference-style
  card supplied in the user's design reference; the family is documented by
  Intel: <https://www.intel.com/content/www/us/en/products/details/discrete-gpus/arc/desktop/a-series.html>.
- `intel-arc-pro-reference.webp` — Intel Arc Pro A60 single-slot product
  photograph; product family: <https://www.intel.com/content/www/us/en/products/details/discrete-gpus/arc/workstations/a-series.html>.
  Image source: <https://cdn.blueally.com/cpguard/images/workstation/a60/arc-pro-a60-top.png>.
- `intel-arc-pro-b50.webp` — Intel Arc Pro B50 product render, identified by
  the card's printed `intel ARC PRO B50` model branding. White studio backdrop
  removed and transparent margins trimmed; the hardware itself is unchanged.
  Product page: <https://www.pccasegear.com/products/71824/intel-arc-b50-pro-gddr6-16gb>.
  Image source: <https://files.pccasegear.com/images/33P6PEB0BB-add2.jpg>.
  Intel's product datasheet confirms the B50-specific dual-slot design:
  <https://www.intel.com/content/dam/www/central-libraries/us/en/documents/2026-03/datasheet-b50-gpu.pdf>.
- `intel-igpu-chip.webp` — Intel processor-package portrait used for integrated
  graphics; it is intentionally not a discrete Arc retail card.

Known Arc B570 AIB boards use real vendor product imagery, selected from the
subsystem vendor in the dashboard-only mapper. ASRock ships the same dual-fan
Challenger shroud on the B570 and the B580, but each card has its own portrait
from ASRock's photo set, so the B580 never borrows the B570 file:

- `intel-arc-b570-acer.webp` — Acer Nitro Intel Arc B570 OC product identity:
  <https://www.acer.com/us-en/desktops-and-all-in-ones/components/nitro-intel-arc-b570-oc-10gb/pdp/DP.Z4CWW.P01>.
  Image gallery source:
  <https://www.overclockers.co.uk/dw/image/v2/BLRM_PRD/on/demandware.static/-/Sites-master-catalog-ocuk/default/dwbfaa4e5e/images/data/product/47/580174/f6412f5daa282749bcffd1fa8916a2a55040eba7.png?sw=672>.
- `intel-arc-b570-asrock.webp` — ASRock Intel Arc **B570 Challenger
  10GB OC** (dual-fan, 2 × 100 mm shroud). The dashboard uses this portrait for
  ASRock B570 cards only; the Arc B580 Challenger has its own portrait below,
  so the B580 never borrows this file. The artwork is a cut-out of ASRock's
  straight-on product photograph: the board itself is unchanged, but removing
  the white studio backdrop left a thin light matte fringe along the top/right
  contour, so it renders softer than the CG-style portraits. That is the reason
  the B580 gets ASRock's cleaner three-quarter render instead of this reuse.
  Product page:
  <https://www.asrock.com/Graphics-Card/Intel/Intel%20Arc%20B570%20Challenger%2010GB%20OC/index.us.asp>.
  Image source:
  <https://www.asrock.com/Graphics-Card/photo/Intel%20Arc%20B570%20Challenger%2010GB%20OC%28L2%29.png>.
- `intel-arc-b580-asrock.webp` — ASRock Intel Arc **B580 Challenger 12GB OC**
  board on the same dual-fan shroud, three-quarter view, board only: no text
  overlay, watermark, cables or box. ASRock's photo directory serves it as
  8-bit palette + `tRNS`; it is converted here to 32-bit RGBA with the
  palette's transparency preserved exactly, cropped to the alpha bounding box
  with an even 4 px transparent margin, and not resized, recoloured or
  sharpened (every output pixel is byte-identical to the source crop). The
  dashboard uses it only when the adapter name or the decoded subsystem model
  says `Challenger` (the user's board reports `SUBSYS_60211849`, which
  `src/renderer/pure/aib.ts` decodes to ASRock `Challenger`); an ASRock B580
  that cannot be identified - including the triple-fan Steel Legend and the
  other ASRock board brands - keeps the neutral illustration. ASRock serves
  this same card render on the B570 Challenger page too, which matches the
  shared shroud; the two files stay separate so B570 owners see the B570 art.
  Product page:
  <https://www.asrock.com/Graphics-Card/Intel/Intel%20Arc%20B580%20Challenger%2012GB%20OC/index.us.asp>.
  Image source:
  <https://www.asrock.com/Graphics-Card/photo/Intel%20Arc%20B580%20Challenger%2012GB%20OC%28L4%29.png>.
  Provenance: vendor product imagery, copyright ASRock, used here as
  representative product art (not a redistribution licence).
- `intel-arc-b570-sparkle.webp` — SPARKLE Intel Arc B570 Guardian OC:
  <https://www.sparkle.com.tw/en/B570-GUARDIAN>.
  Image source:
  <https://www.sparkle.com.tw/files/20241203220844126.png>.

## AMD Radeon

The generic AMD family portraits use real review/product images from the
TechPowerUp GPU database review galleries (the card itself is transparent;
the dashboard does not use the surrounding review page):

- `amd-radeon-r9-200-300-reference.webp` — Radeon R9 290 reference design:
  <https://www.pngkit.com/bigpic/u2w7e6y3y3a9t4w7/>. Image source:
  <https://www.pngkit.com/png/full/218-2189057_graphics-card-png-file-amd-r9-290.png>.
- `amd-radeon-rx-480-580-reference.webp` — Radeon RX 480 reference:
  <https://www.techpowerup.com/review/amd-rx-480/>.
- `amd-radeon-rx-5000-6000-reference.webp` — Radeon RX 6800 XT reference:
  <https://www.techpowerup.com/review/amd-radeon-rx-6800-xt/>.
- `amd-radeon-rx-7000-9000-reference.webp` — Radeon RX 9070 XT partner-board
  product image, used as the current RDNA4 representative:
  <https://www.techpowerup.com/review/sapphire-radeon-rx-9070-xt-pulse/>.
- `amd-radeon-rx-9070-xt-xfx.webp` — XFX Radeon RX 9070 XT MERCURY (ARGB)
  board: the black MERCURY shroud with its ARGB light strip, three-quarter
  view. Converted to 32-bit RGBA and trimmed (the supplied PNG is 8-bit
  palette + `tRNS`; its transparency is preserved exactly, with an even 4 px
  transparent margin and no recolour, sharpening or added background). This is
  the XFX MERCURY board for the RX 9070 XT, not a claim about the user's exact
  SKU, and it is the only RDNA4 portrait the dashboard maps (subsystem vendor
  0x1EAE / 0x1682 -> `xfx` in `aib.ts`); every other RDNA4 partner board keeps
  the neutral illustration.
  Product page: <https://www.xfxforce.com/gpu/amd-radeon-rx-9000-series>.
  Image source:
  <https://cdn.prod.website-files.com/5cfd6904982a74dce7f1d35c/67a689c1e34281e5578bfa04_RGB.png>.
  Provenance: vendor product imagery, copyright XFX, used here as
  representative product art (not a redistribution licence).
- `amd-radeon-vega-reference.webp` — Radeon RX Vega 64 reference:
  <https://www.techpowerup.com/review/amd-radeon-rx-vega-64/>.
- `amd-radeon-igpu-chip.webp` — AMD iGPU chip portrait supplied in the user's
  design reference.
- `amd-radeon-mobile-module.webp` — real AMD Ryzen 5 7535HS mobile/APU package
  photograph; it is kept distinct from the desktop-style AMD iGPU chip
  portrait. Image source: <https://images.fusionww.com/Prod/Images/ProductCatalogImages/3813.png>.

## NVIDIA GeForce

The NVIDIA portraits use the real Founders Edition product images from the
corresponding TechPowerUp review galleries:

- `nvidia-gtx-reference.webp` — GeForce GTX 1080:
  <https://www.techpowerup.com/review/nvidia-geforce-gtx-1080/>.
- `nvidia-rtx-reference.webp` — GeForce RTX 2080 Founders Edition:
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-2080-founders-edition/>.
- `nvidia-rtx-2070-reference.webp` / `nvidia-rtx-2080-reference.webp` — RTX
  2070/2080 Founders Edition:
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-2070-founders-edition/>,
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-2080-founders-edition/>.
- `nvidia-rtx-3070-reference.webp` / `nvidia-rtx-3080-reference.webp` — RTX
  3070/3080 Founders Edition:
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-3070-founders-edition/>,
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-3080-founders-edition/>.
- `nvidia-rtx-4070-reference.webp` / `nvidia-rtx-4080-reference.webp` — RTX
  4070/4080 Founders Edition:
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-4070-founders-edition/>,
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-4080-founders-edition/>.
- `nvidia-rtx-5070-reference.webp` / `nvidia-rtx-5080-reference.webp` — RTX
  5070/5080 Founders Edition:
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-5070-founders-edition/>,
  <https://www.techpowerup.com/review/nvidia-geforce-rtx-5080-founders-edition/>.
