<div align="center">
<img src="launcher/assets/logo.jpg" width="84" alt="">

# SandyPascal Edition

**A Windows launcher for GTA VI with support for older CPUs and GPUs**

Windows x64 &nbsp; · &nbsp; v1.0.8 Beta &nbsp; · &nbsp; English / Русский

### [Download Portable ZIP (v1.0.8)](https://github.com/alerthw/SandyPascal/releases/download/v1.0.8/SandyPascal-v1.0.8-win64.zip)

[Release notes](https://github.com/alerthw/SandyPascal/releases/tag/v1.0.8) &nbsp; · &nbsp; [Русская инструкция](README.ru.md) &nbsp; · &nbsp; [Discord](https://discord.gg/r9uCb43Rk7)
</div>

![SandyPascal home screen](docs/home-en.png)

SandyPascal pairs a graphical launcher with an adapted VODKA runtime. It can translate instructions on CPUs without AVX2 and emulate mesh shaders on GPUs such as NVIDIA Pascal. Each feature has its own compatibility switch.

**Bring your own game files.** The supported target is the Series S build **1.0.2.1** with accessible game files. This unofficial project is independent of Rockstar Games and Take-Two.

## Updating to 1.0.8

Extract the full portable ZIP into a fresh folder (or use the launcher's built-in auto-updater). Keep the launcher, runtime, and shader pack together. Existing shader and DirectStorage caches are reused automatically with **0% rebuild**.

**What's new in v1.0.8:**
- **Bulletproof zero-dropout audio (even at 1 FPS):** Isolates `audEngine` + `larp-dsp` under Windows MMCSS `"Pro Audio"` + `TIME_CRITICAL` on the dedicated audio core (`6C+`, unpinned on `4C`), keeps XMA decoders (`2/3/4` workers by CPU) and `larp-frame-pacer` at `HIGHEST` so they never preempt real-time audio, raises ring/hold buffers to `500 ms`, and adds a `5.0 ms` DSP dry-passthrough deadline guard.
- **Fixed v1.0.7 loading crash on GTX 1060 / 4C CPUs:** Resolved the `heapfeed.rs` `single_overlap` slice bounds panic on unaligned upload spans and replaced `heap_scatter=1 / heap_gap=8192` with `heap_scatter=0 / heap_gap=4096` + `is_sorted_by_key` fast path.
- **RAGE active-worker cap (`LARP_RAGE_WORKERS=auto`, Issue #7):** Automatically caps RAGE's 14-thread shared worker pool (`2` on 4T, `3` on 8T, `4` on 12T, `5` on 16T, `8` on 17T+) to eliminate CPU starvation, cache-line thrashing, and 1–2s micro-freezes on 4C/8T Ivy Bridge and 8C/16T Sandy Bridge CPUs.
- **Eliminated `40–79 ms` WDDM `copy_queue.Signal()` hitches & sparse unmap spikes:** Removed duplicate per-submission `signal_copies()` calls (`tile_sig_us` dropped `8.7 ms → 0.13 ms`), added strict prelude-to-copy-queue ordering, and tightened calm-paced sparse unmaps during urgent map bursts.
- **GPU & Launcher polish:** Auto-syncs `meshemu/skip-shadows.txt` when `shadow_rendering = off`, adds the live-safe `Boost FPS` F10 preset, and adds accurate Windows GPU diagnostics (note: **AMD Polaris RX 400/500** lacks D3D12 Enhanced Barriers and Wave32 on Windows Adrenalin; supported Windows GPUs are NVIDIA GTX 10xx+/RTX, AMD RX 5000+, and Intel Arc; Polaris requires Linux Mesa RADV + `vkd3d-proton`).

## Play in three steps

1. **[Download and extract SandyPascal-v1.0.8-win64.zip](https://github.com/alerthw/SandyPascal/releases/download/v1.0.8/SandyPascal-v1.0.8-win64.zip), then open SandyPascal.exe.** Keep the extracted runtime and shader pack alongside the launcher. No administrator setup is required.
2. **Connect your game.** Check the folder found by the launcher. To skip the search, click **Choose file…** and select **game_scarlett_master.exe**. Leave the hardware options on **Auto** and click **Confirm and continue**.
3. **Click Play.** The launcher remembers your selection on this PC. The first run can take longer while shaders and pipelines are prepared.

Use the language menu in the title bar or setup window to switch between **System**, **English** and **Русский**. System follows the Windows display language and falls back to English. This now updates **both** the launcher UI and the in-game **F10** settings menu.

<details>
<summary><b>See the first launch screen</b></summary>

![Game selection and automatic hardware profile](docs/setup-en.png)

Screenshots use a test profile. Your hardware and game path will differ.
</details>

## Hardware and controls

| Component | What to expect |
| --- | --- |
| Windows | x64, .NET Framework 4.8 for the single-file launcher, [Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) for the interface |
| CPU | AVX, SSE4.2 and OS support required. Auto selects native execution or AOT translation. |
| GPU | Compatible DirectX 12 driver, Enhanced Barriers, Shader Model 6.6 and Wave32. Auto selects native mesh shaders or emulation. |
| Graphics | Automatic, Performance, Balanced, Quality and Custom profiles. Select Custom for manual resolution and upscaling. |
| In game | **F9** shows performance metrics. **F10** opens the settings overlay. |

## Help

- **Prefer a portable folder?** Extract the complete Windows ZIP and run SandyPascal.exe inside it. Keep runtime and sp-probe.exe beside it. GitHub’s Source code archives are for development.
- **Multiple installations?** Select the intended folder in the path field. To switch later, use **Game folder & profile**. The launcher checks nearby folders and local fixed drives, skipping system folders. It does not move game files.
- **Missing files?** Check the pack folder and RPF archives beside the game executable. Use **Check installation** for diagnostics.
- **Updating from 1.0.0?** Run the new standalone EXE directly or extract the new portable ZIP into a fresh folder. Both use the same local profile. Back up important data before changing builds.
- **Privacy and storage.** Profiles, cache, logs and game data live under %LOCALAPPDATA%\SandyPascalEdition. The standalone build stores its components under versions\1.0.5 there. Only install trusted plugins in runtime/mods.
- **Found a problem?** [Open an issue](https://github.com/alerthw/SandyPascal/issues/new) with your Windows version, CPU, GPU, driver and reproduction steps. Remove personal paths and identifiers from logs. Do not upload saves or game files.

### Beta limitations

Unsigned builds. Compatibility and performance depend on the system. The launcher reports local runtime data. Location estimates are approximate, mission script hashes are known for 98 of 182 story nodes, and the cutscene indicator is heuristic. The current release was tested offline without launching the game.

<details>
<summary><b>Build from source</b></summary>

Use PowerShell 7, Rust MSVC x64, Visual Studio C++ Build Tools and a Windows SDK with DXC. Point Dependencies at the runtime folder from the portable ZIP containing D3D12, fsr, SDL3.dll and sdl3-license.txt. Extract [ViceHook v0.13.0](https://github.com/0x000NULL/vicehook/releases/tag/v0.13.0) separately with its bin and SDK directories.

~~~powershell
./Build.ps1 -Dependencies ./dependencies/runtime -ViceHook ./dependencies/hook
./Test-Telemetry.ps1 -ViceHook ./dependencies/hook
cd launcher
cargo test --locked -p sandypascal-launcher
~~~

The launcher is built in package. Never distribute package/fixture or test libraries. To wrap a clean portable ZIP with a single SandyPascal directory at its root, run Build-Bundle.ps1 with -Zip and -Output from the repository root.

</details>

### Credits

Based on [VODKA](https://github.com/skuza-oss/vodka), local revision 17701b7. See the [runtime license](runtime/LICENSE) and third-party notices in the source. Telemetry adapts [GTA6RPC](https://github.com/ras-rap/gta6-rpc/tree/c05fa8dafc623c23e5941590df5e08aa734f0a1d) and uses ViceHook. See [data credits](telemetry/NOTICE.md), [GTA6RPC license](telemetry/LICENSE) and [ViceHook license](telemetry/LICENSE-ViceHook). Names and artwork belong to their respective owners.
