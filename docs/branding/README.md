# Arc Power branding

The approved blue gradient mark is preserved in `Arc-Power-Mark.svg`. The
complete product lockup is `Arc-Power-Main-Logo.svg`, with the original lettering
stored as paths so that rendering does not depend on an installed font.
`Arc-Power-Main-Logo.png` is transparent. `Arc-Power-Main-Logo-Navy.png` is the
README version, keeping the white lettering visible in both light and dark themes.

The four mark paths share these colors:

| Part | Gradient |
|---|---|
| Left | `#8FD8FF` → `#4CC2FF` at 55% → `#1F9CE8` |
| Right | `#69CFFF` → `#3978E8` |
| Bottom | `#2BC4D7` → `#4CC2FF` |
| Center | `#8FD8FF` |

Opaque artwork uses `#10121E`; lettering uses `#FFFFFF`. Desktop icons and UI
marks have transparent backgrounds. Preserve the path geometry, gradient
directions, original lettering, and smooth antialiased edges when exporting.
Render each required raster size directly from the vector geometry, without
upscaling an existing PNG or adding a shadow, texture, or sharpening.

The ICO files in `src/assets/app-icon.ico`, `build/icon.ico`, and
`build/installerIcon.ico` contain exactly five PNG frames: 16, 32, 64, 128, and
256 pixels. Their matching PNG sources are used by the application, installer,
and website. The embedded `TRAY_ICON_DATA_URL` in `src/main/tray.js` must match
`src/assets/tray-icon.png` whenever that 32 pixel asset changes.

The website keeps its 1200 × 630 social preview in `website/assets/og.png` and
its 1920 × 360 banner in `website/assets/discord-banner.png`.

The installer header and sidebar are rasterised per system DPI from these
vectors, never upscaled from an existing bitmap. The wizard controls are
100 × 35 (header, control 1046) and 109 × 193 (welcome and finish sidebar)
dialog units, and the dialog manager's own dialog-unit mapping of the wizard
font (Segoe UI 9) gives 175 × 66 and 191 × 362 at 96 DPI, 200 × 88 and
218 × 483 at 120, 250 × 109 and 273 × 603 at 144, 300 × 131 and 327 × 724 at
168, and 325 × 140 and 354 × 772 at 192.

Every row but 144 was measured, not scaled: the IDD_INST template of a
compiled setup is loaded, its font point size is rewritten to the point size
that produces the target DPI's pixel height on a 96 DPI host, and the control
rects come from the dialog manager (`CreateDialogIndirectParam` +
`GetClientRect`). 96 DPI reproduces the shipped 175 × 66 / 191 × 362, which is
the calibration. 144 DPI cannot be asked of a 96 DPI host at all - 9 pt at
144 DPI is an 18 px font and a dialog template can only name whole points - so
that row is derived from the same rule after the rule reproduced all 15
measurable point sizes. See the level table in
`scripts/build-installer-art.mjs`.

`build/setup.nsi` embeds one 24bpp BMP per DPI and swaps it in `.onGUIInit`.
Each variant adds two navy bleed pixels on the right and bottom so a pixel of
size mismatch cannot show the dialog background. The selection takes the
largest level the system DPI has reached, so every standard Windows scaling
(100/125/150/175/200%) fits exactly and a custom ratio between two levels
leaves a small page-coloured band instead of cropping the accent strip off the
art's right edge. Above 200% the 200% art is used and that band is wider, and
if the DPI probe itself fails, MUI's own header and sidebar stay and leave the
same kind of band. `installerHeader.bmp` (150 × 57) and
`installerSidebar.bmp` (164 × 314) are the historical pair MUI embeds and the
fail-closed fallback; they are not the control size at any DPI. Regenerate the
variants with `node scripts/build-installer-art.mjs`.

## Installer art: the files to commit

`node scripts/build-installer-art.mjs` renders the ten DPI variants and
rewrites `build/generated/installer-art.nsh`. These eleven paths are build
inputs, not scratch output: commit them together. A clone that lacks them has
to regenerate them (which needs headless Edge) before `build/setup.nsi` can
compile.

```text
build/generated/installer-art.nsh
build/installerHeader-177x68.bmp
build/installerHeader-202x90.bmp
build/installerHeader-252x111.bmp
build/installerHeader-302x133.bmp
build/installerHeader-327x142.bmp
build/installerSidebar-193x364.bmp
build/installerSidebar-220x485.bmp
build/installerSidebar-275x605.bmp
build/installerSidebar-329x726.bmp
build/installerSidebar-356x774.bmp
```

The frozen pair `build/installerHeader.bmp` (150 × 57) and
`build/installerSidebar.bmp` (164 × 314) is already tracked and never belongs in
that list: the generator refuses to finish if it rewrites either one. Their
bytes and the 96 DPI variants' bytes are pinned in
`test/nsis-setup-source.test.js`, so a content change has to be deliberate.

Reference artifact (1.4.0, built 2026-12-08): the payload, installer and
portable hashes below let a later operator tell a reproduced artifact from a
drifted one. Two consecutive distribution builds produced these exact sizes and
hashes, and recompiling `build/setup.nsi` with `makensis /V2 /WX` reproduced the
same installer bytes, so the pair is deterministic on this host:

| Item | Size | SHA-256 |
| --- | ---: | --- |
| `win-unpacked\Arc Power.exe` (payload) | 43,596,288 | `ed50ba23a4dbecfb7e504956e7392fa57d5740c7f81a6b6aa2d7eaea2c3c1472` |
| `Arc-Power_Installer.exe` | 47,086,420 | `cf86b20926be79eee38e2faf437c87bc8ed43ee0dbabe9846fdf6a84cc720c79` |
| `Arc-Power_Portable.exe` | 46,304,982 | `b53d740ae6064455922115423729d35fce013f16054f157039f6d8b2340ae526` |

Compiler: NSIS v3.04 (`makensis.exe`). `scripts/build-nsis-setup.mjs`
resolves it from `MAKENSIS_PATH` first, then `PATH`; the electron-builder cache
under
`%LOCALAPPDATA%\electron-builder\Cache\nsis-3.0.4.1\nsis-3.0.4.1-1mx3n\Bin`
is only a fallback. `Arc-Power_Tauri.zip`
is deliberately not pinned: `tar` stores member timestamps, so its bytes change
between two builds of identical files.

## Product naming

The user-visible brand string is `Arc Power ~ Yams` exactly: one space either
side of U+007E. It is what Apps & features shows as the publisher
(`build/setup.nsi` `Publisher`) and what the executables carry as PE
version-resource `CompanyName` / `LegalCopyright` (`tauri.conf.json`
`bundle.publisher` / `bundle.copyright`, and the portable wrapper's
`LegalCopyright` in `scripts/build-tauri-dist.mjs`).

Every path-like name stays `Arc Power`: `productName`, the executable, the
install folder, shortcuts, `%APPDATA%\ArcPower*` and the uninstall key. The
tilde is a display-only character and must never enter a filename or
`productName`, because those names are hardcoded across the installer, the
launcher commands and the update channel.
