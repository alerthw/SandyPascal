# SandyPascal Studio 2.0.0

[Русский](README.ru.md) · [Credits](ATTRIBUTION.md) · [Change log](CHANGELOG.md)

Windows x64 compatibility runtime and launcher for D3D12 (built on PascalVice 0.9.22 / VODKA 0.9.1 / meshemu 1.5.1). Supply your own compatible installation. The package contains no game files.

> **Upgrading from v1.1.x?** Run **Tools -> Offline Shader Precompilation (`Balanced`)** once after updating. The launcher shows a one-time notice until preparation finishes.

## Get started

1. Extract the entire archive to a writable folder. Keep the previous build until you have verified the update.
2. Run **SandyPascal.exe**. Check your local installation, language, GPU and graphics profile.
3. Check the cache location in **Tools**. Select a drive before preparing shaders if you want a separate copy.
4. Run **Balanced** offline preparation, then choose **Play**.

## Controls and profiles

- **F9** shows frame times and hardware use. With frame generation enabled, compare real and displayed FPS. Also check pacing and 1% lows.
- **F10** opens the settings sidebar. Use the mouse or arrows, Tab and Esc. Some changes take effect at restart. Changing resolution or scaling can interrupt rendering.
- Studio and F10 share ten profile choices, including Balanced (8 GB), Boost FPS and Custom. Editing a profile setting saves a custom snapshot. Profiles leave input bindings alone.
- With stock controls, V cycles camera distance in the world. Hold Q in a vehicle and scroll to change radio stations. Hold Mouse5 for mouse control of the left stick. Aircraft pitch uses Num8/Num5 or Shift/Ctrl, roll uses Num4/Num6. Review existing custom bindings separately.
- To compare tick pacing, toggle tick hold in the engine settings, restart and repeat the same route.

## Storage and offline preparation

Auto looks for an existing populated cache. Selecting a drive creates a fresh folder under SandyPascalCache. The launcher copies shaders, pipeline history, images, DirectStorage and available meshemu data. It verifies file sizes and SHA-256 before saving the selection. The original copy stays available. Saves and settings remain in place. Selecting Auto restores automatic selection without merging any later changes.

Prefer an SSD. Leave space for the full copy and additional headroom. Keep Studio open with the game closed during migration. Reconnect a missing drive or select Auto in Tools. The original archives remain on the game drive and can still generate disk traffic.

Run these commands from the Studio folder in PowerShell for diagnostics.

~~~powershell
.\SandyPascal.exe --preflight
.\SandyPascal.exe --prepare-shaders balanced
~~~

Fast skips pipeline replay. Balanced and Full use recorded draws on supported adapters. For mesh emulation the second stage verifies known pairs, including shared conversions. A new installation can have no history. The scanner cannot discover every resource inside game archives. New scenes, settings, drivers or translator changes can still require work during gameplay.

Startup preloading is a separate setting. Keep Auto on Pascal. Forcing Full can enqueue more than 100,000 variants. Check the log for stalls and RAM skips even when no progress banner is shown.

## Compatibility

| Configuration | Notes |
|---|---|
| Sandy Bridge and Ivy Bridge | Requires SSE4.2, AVX and OS support for AVX. This build targets Sandy Bridge. |
| Pascal | Uses meshemu and selective preload. Check real FPS and VRAM without frame generation first. |
| RTX, Radeon and Intel Arc | Device capabilities and drivers determine the selected path. Reduce texture detail if a 6 GB card runs out of memory. |
| Polaris, RDNA1 and RDNA2 | Adapter-specific barrier and compiler paths need hardware testing for driver hangs. |
| Wine and Proton | Experimental. This build targets Windows. |

Keep latest.log and previous.log before restarting after a fault. Record the driver, profile, frame generation mode and location. Preserve the cache until diagnostics are complete. The launcher uses WebView2.

## Upstream and credits

This branch builds on [CheatoOfficial/PascalVice 0.9.22](https://github.com/CheatoOfficial/PascalVice), including BudgetVice 1.0.0, VODKA 0.9.1 and meshemu 1.5.1. SandyPascal integrates AVX1 compatibility, larp-recomp, tequila-sound, the localized Studio interface and hardware profiles. See [ATTRIBUTION.md](ATTRIBUTION.md) for the upstream contributors. The project uses [GPL-3.0-or-later](LICENSE). Third-party components retain their own licenses.
