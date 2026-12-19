<p align="center">
  <img src="docs/branding/Arc-Power-Main-Logo-Navy.png?v=1.4.2" alt="Arc Power" width="540">
</p>

<p align="center">
  <a href="https://discord.gg/nXAjasHy6e">
    <img src="https://api.iconify.design/simple-icons/discord.svg?color=%235865F2" alt="Join the Arc Power Discord" title="Join the Arc Power Discord" width="56" height="56" style="vertical-align: middle;">
  </a>
  &nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://ko-fi.com/arcpower">
    <img src="docs/branding/support-us-ko-fi.png" alt="Support Us on Ko-fi" title="Support Us on Ko-fi" width="260" style="vertical-align: middle;">
  </a>
</p>


# Arc Power Ver. 1.4.2

Arc Power is an open source Windows application for Intel Arc GPU tuning, monitoring, and control. Version 1.4.0 adds **Auto Tuning** for Arc B570 and B580 - one supervised run to a stable overclock and undervolt - and a new **Overlay Editor** for the in-game overlay, alongside a UI refresh across the app.

Arc Power is a free, non-profit tool, built and maintained at our own expense — there are no paid tiers or ads, only optional support through [Ko-fi](https://ko-fi.com/arcpower) for anyone who wants to help cover the costs.

## Version 1.4.0 highlights

- **Auto Tuning, for Intel Arc B570 and B580.** One supervised run finds a stable overclock and undervolt: power limit to the accepted maximum, a +30 mV voltage offset, core in 25 MHz steps to +175 MHz, then VRAM in 25 MHz steps to 2500 MHz, validated by 60 s final checks (core, then the combined core + VRAM tuple).
- **New Overlay Editor.** One place for the renderer, your saved layouts and the metrics, with a live preview built from the same formatter the in-game overlay uses. Layouts are assembled from up to 12 rows of 32 stats, and anything saved before this release migrates on first save.
- **A UI refresh across the app.** Dashboard, Graphics, Tuning and Overlay now share one page grammar, with tighter cards, capsule controls and dropdowns that no longer clip long GPU names.

The full list, including the tray quick actions and the 1.3.6 fixes, is in the [changelog](CHANGELOG.md).

## Upgrading from 1.3.6

The upgrade is designed to preserve user data in `%APPDATA%\ArcPower`.

## What Arc Power does

- Tune supported GPU clocks, power limits, voltage offsets, and fan controls.
- Monitor GPU, CPU, memory, frame rate, and frame time data.
- Configure the Arc Power or RTSS in-game overlay, including optional CPU/GPU chip labels, compact value units, and a shared Celsius/Fahrenheit temperature setting.
- Record video and Instant Replay with configurable encoders, CBR/VBR/CQP/ICQ rate control, improved audio capture and replay saving, and a global start/stop recording hotkey.
- Save and apply named profiles, including at Windows logon.
- Adjust supported graphics options and reversible Windows settings.
- Sharpen games and enlarge smaller windowed games with independent Arc Image Sharpening and ASR controls.
- Browse Intel Arc and Arc Pro driver versions in the Driver Library, review release information, and download or remove driver installers.

Controls depend on the capabilities reported by the selected device and its driver. Arc Power does not enable unsupported controls.

## Supported hardware

| GPU | Architecture | Verified support |
|---|---|---|
| Arc A3 / A5 / A7 series | Alchemist | **Verified - Working** |
| Arc B580 / B570 | Battlemage | **Verified - Working** |
| Arc Pro Series| Alchemist & Battlemage & Crescent Island | **Verified - Tweaks & Telemetry only** |
| Arc iGPU | Alchemist & Battlemage & Crescent Island | **Verified - Tweaks & Telemetry only** |

### Support status

AMD and NVIDIA adapters may appear for telemetry when their vendor libraries are available. Tuning controls require an Intel Arc GPU.

## Install

Arc Power requires Windows 10 or 11, 64 bit, and an installed Intel graphics driver for Arc features. Download the [latest published release](https://github.com/YamsSE/Arc-Power/releases/latest):

- **Installer:** `Arc-Power_Installer.exe` installs Arc Power and supports elevated apply-at-startup behavior.
- **Portable:** `Arc-Power_Portable.exe` runs without installation.

Both distributed builds request Windows administrator approval at launch.

To run from source, install Node.js 22.6 or newer:

```bash
npm install
npm start
```

`npm start` builds and launches the native Tauri host through `scripts/run-tauri.ps1`; `npm run start:mock` runs the same with the mock backend. The first run also needs the Tauri frontend dependencies (`npm ci --prefix src-tauri/frontend-deps`, below).

`scripts/run-tauri.ps1` is local-only (git-ignored), so `npm start` and `npm run start:mock` need it supplied. The other build scripts (`build-tauri-frontend.mjs`, `build-tauri-dist.mjs`, `build-nsis-setup.mjs`, `build-installer-art.mjs`, `capability-coverage.mjs`) are tracked, and `npm run dist` runs from the repository - it needs the built release host, plus NSIS for `--with-installer`. Packaged builds and the WebView2 CDP drivers under `src-tauri/tests/webview2/` do not need `run-tauri.ps1`.

Build the Tauri renderer and the Windows release host with your Rust and Windows SDK toolchain, then stage the distribution with NSIS. `run-tauri.ps1 -BuildOnly -Release` builds the frontend and the host; the staging command reads the runtime files directly from this checkout.

```powershell
npm ci --prefix src-tauri/frontend-deps
powershell -File ./scripts/run-tauri.ps1 -BuildOnly -Release
node scripts/build-tauri-dist.mjs src-tauri/target/release/arc-power-tauri.exe dist-tauri/1.4.2 --native-only
```

Add `--with-installer` to also compile `Arc-Power_Installer.exe`, the per-machine NSIS setup; without it only the portable wrapper is staged. `npm run dist -- <exe> <outdir> [--with-installer] --native-only` runs the same command, and bare `npm run dist` prints the usage. Choose a new output folder for every build: staging writes `latest.json` beside the output and at the repository root (the canonical pointer), where `folder` is relative to the repository root and `kind` is `release`, or `test` for `dist-test-*` folders.

## First steps

1. Select the Arc adapter to control if your system has more than one GPU.
2. Use Dashboard for status, Monitoring for live data, and Tuning for supported GPU controls.
3. Choose a value and select Apply. The first overclocking apply requires accepting the warranty notice. Extended ranges require a separate confirmation.
4. Visit Graphics for supported display and frame options, or Tweaks for reversible Windows settings.
5. Open Monitoring, then Overlay to configure the in-game display and its shortcuts.

Profiles can save, load, rename, and delete tuning configurations. Enable Start at boot to apply the active profile when Arc Power starts. Settings include Windows startup behavior, themes, telemetry logging, and cache maintenance.

The default overlay shortcuts are **CTRL+O** for the Arc Power overlay and **CTRL+P** for the advanced panel. Change them in Overlay settings if another application uses the same shortcut.

## Arc Image Sharpening and ASR

Enable **Arc Image Sharpening** in Graphics and choose a strength from 0% to 100%. In Game Profiles, open the game's Graphics settings, choose an override or Use global, and select **Launch game**. The global switch must be on for per-game sharpening to take effect. A game started normally through Steam or Epic needs to be relaunched through Arc Power before sharpening can attach. RTSS is not required, and Arc Power does not add files to the game's folder or download a sharpening runtime before launch.

For **ASR**, set the game to Windowed mode at a resolution smaller than your display and enable Arc Super Resolution in Graphics or Advanced Overlay. Game Profiles → Graphics also offers **Use global / On / Off**: On enables ASR for that game even with the global default Off, while Off excludes it with the global default On. Keep the game in front while it is enlarged; switching away restores its normal window. ASR works with automatically detected or manually added game executables and does not require launching through Arc Power. Sharpening remains a separate setting and can also be enabled during ASR.

Sharpening's managed launcher currently supports x64 games. The new path was verified with a DX11 fixture and Expedition 33 in DX12 on a B580, including simultaneous ASR and sharpening. Vulkan, DX9, DX10, OpenGL, other display modes, and other games have not been verified by those tests. See the [validation details](docs/managed-sharpening-validation.md) for measurements and limits.

## Safety and troubleshooting

Overclocking can damage hardware and may void warranties. Monitor temperatures, power, and stability. Arc Power uses reported or verified device limits and checks applied values by reading them back. A failed read-back is reported as a failed apply.

VF curve points follow the voltage and frequency steps reported by the driver. Arc Power reads back the complete LIVE curve after each write. An exact match succeeds; a difference of at most one reported driver step per point is shown as a driver adjustment. Larger remaps, unstable read-back, and a write that leaves LIVE unchanged are reported as a failed apply, with the requested draft preserved. B580 curve behavior still needs a successful hardware verification against IGS. Keep both GPU core offsets at zero before applying a custom curve.

- **A control is unavailable:** the selected GPU or driver does not report that capability.
- **An apply requests permission:** approve the Windows UAC prompt. The installed build is recommended for startup applies.
- **The overlay is missing:** enable it in Monitoring, then check the selected GPU, shortcut, and overlay mode.
- **Startup profile did not apply:** select a profile, accept the warranty notice, and enable Start at boot.
- **The interface looks incorrect after an update:** use Settings, Maintenance, then Clear cache and restart.

For diagnostics, enable Log to file in Settings. Telemetry logs are saved in your Documents folder.

## Project links

- [Download Arc Power](https://github.com/YamsSE/Arc-Power/releases)
- [Feature and safety details](docs/features.md)
- [Website](https://yamsse.github.io/Arc-Power/)
- [License](LICENSE)
- [Third-party notices](THIRD_PARTY_NOTICES.txt)

Arc Power is not affiliated with or endorsed by Intel Corporation. OBS integration is powered by [Ascent OBS](https://github.com/judehek/ascent-obs).

Arc Power is Developed with the Help of AI Tools, Authored and Reviewed by [@YamsSE](https://github.com/YamsSE) and [@SixPie174632251](https://github.com/SixPie174632251)
