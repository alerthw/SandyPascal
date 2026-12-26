<div align="center">
<img src="launcher/assets/logo.jpg" width="84" alt="">

# SandyPascal Edition

**A Windows launcher for GTA VI with support for older CPUs and GPUs**

Windows x64 &nbsp; · &nbsp; v1.0.7 Beta &nbsp; · &nbsp; English / Русский

### [Download Portable ZIP (v1.0.7)](https://github.com/alerthw/SandyPascal/releases/download/v1.0.7/SandyPascal-v1.0.7-win64.zip)

[Release notes](https://github.com/alerthw/SandyPascal/releases/tag/v1.0.7) &nbsp; · &nbsp; [Русская инструкция](README.ru.md) &nbsp; · &nbsp; [Discord](https://discord.gg/r9uCb43Rk7)
</div>

![SandyPascal home screen](docs/home-en.png)

SandyPascal pairs a graphical launcher with an adapted VODKA runtime. It can translate instructions on CPUs without AVX2 and emulate mesh shaders on GPUs such as NVIDIA Pascal. Each feature has its own compatibility switch.

**Bring your own game files.** The supported target is the Series S build **1.0.2.1** with accessible game files. This unofficial project is independent of Rockstar Games and Take-Two.

## Updating to 1.0.7

Extract the full portable ZIP into a fresh folder (or use the launcher's built-in auto-updater). Keep the launcher, runtime, and shader pack together. Existing shader and DirectStorage caches are reused automatically with **0% rebuild**.

**What's new in v1.0.7 (Hybrid 32 Universal):**
- **Universal GPU Mesh Shader routing:** Bundles the single-step corner `meshemu` D3D12 proxy for non-mesh GPUs (NVIDIA Pascal GTX 10 / P106, AMD Polaris RX 400–500, RDNA 1 RX 5000) while **automatically bypassing it** via hardware `D3D12_OPTIONS7` probing on native mesh-shader GPUs (RTX 20–50, GTX 16, RX 6000–9000, Intel Arc A/B) and on Wine/Proton (`vkd3d-proton`).
- **Fixed linear `+75 MB/min` `Pool::Bind` VRAM/RAM leak & Ultra crash:** Bounded `CardConstPool` (32 MiB) and `IndirectSparePool` (32 MiB) return idle `HostList` buffers immediately instead of leaking past 1 GB VRAM and hitting `E_OUTOFMEMORY` on 16 GB RAM / 6–8 GB VRAM systems.
- **OOM-safe F10 graphics presets + Bilingual EN/RU F10 menu:** The in-game **F10** settings overlay now automatically follows the launcher language (`LARP_LANG=en|ru`) or Windows locale instead of showing Russian to everyone, and High/Ultra presets safely fit 8 GB VRAM with live mip re-trimming.
- **Clean reflections & zero mid-game depth-prepass pop-ins:** Eliminates blocky 8×8 reflection cubes and rainbow/acid reflections (`ambient` chroma scrub + `RayMiss` filtering + live Day/Night lighting preset), lowers the `drawn-pipelines.txt` preload RAM floor to 1 GiB, and disables unsafe camera depth-prepass skipping by default.
- **CPU, Intel Arc 6 GB & 4C/8T stability:** Enables `LARP_USER_EVENT=1`, `LARP_USER_SEMAPHORE=1`, `LARP_TEXTURE_AT_CACHE=1`, `LARP_ADAPTIVE_MIP_LIMITS=1`, `LARP_PSO_PREBIND=1`, caps `LARP_KEPT_MIPS_MB=64` on all `<= 6 GB` VRAM GPUs (including Intel Arc A380 & P106-100) and `128` on `<= 16 GB` RAM, and fixes the ~5-second startup `int3` crash (`view_constants_written`).

## Play in three steps

1. **[Download and open SandyPascal.exe](https://github.com/alerthw/SandyPascal/releases/download/v1.0.5/SandyPascal.exe).** It includes the runtime and unpacks it locally on first use. No separate launcher files or administrator setup are required.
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
