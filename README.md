<div align="center">
<img src="launcher/assets/sunset-mark.png" width="84" alt="SandyPascal">

# SandyPascal Studio

**A Windows x64 D3D12 compatibility runtime and desktop launcher for legacy CPUs (AVX1 / SSE4.2) and GPUs (Pascal, Polaris, Arc, RTX)**

Windows x64 &nbsp; · &nbsp; v2.0.0 Beta &nbsp; · &nbsp; English / Русский

### [Download Portable ZIP (v2.0.0)](https://github.com/alerthw/SandyPascal/releases/download/v2.0.0/SandyPascal-v2.0.0-win64.zip)

[Release notes](https://github.com/alerthw/SandyPascal/releases/tag/v2.0.0) &nbsp; · &nbsp; [Русская инструкция](README.ru.md) &nbsp; · &nbsp; [Discord](https://discord.gg/47FNPnnfDa)
</div>

> **Free and open-source, GPL-3.0-or-later** ([LICENSE](LICENSE)). Full upstream credits are listed in [ATTRIBUTION.md](ATTRIBUTION.md).  
> **No game files, copyrighted assets, cryptographic keys, or proprietary GPU runtime DLLs are distributed in this repository or its releases.** Users must provide their own legally obtained local title files.

SandyPascal pairs a lightweight WebView2 desktop launcher with an adapted D3D12 / HLE compatibility runtime (`vodka.exe`). It translates modern AVX2/FMA3/BMI instructions on older CPUs (such as Sandy Bridge / Ivy Bridge with AVX1 + SSE4.2) and provides software mesh-shader emulation plus an isolated legacy D3D12/Wave64 fallback for older GPUs.

## Updating to v2.0.0

Extract the full portable ZIP into a fresh folder. Keep `SandyPascal.exe`, `runtime/`, and `sp-probe.exe` together. Because v2.0.0 upgrades the runtime core to **PascalVice v0.9.22 / VODKA 0.9.1 / meshemu v1.5.1**, use the new **Tools → Offline Shader Precompilation** (`Balanced` mode) in the launcher once before launching to pre-warm your shader cache with zero in-game compilation hitches.

### What's new in v2.0.0 Beta

- **Upgraded Runtime Core (`PascalVice v0.9.22` / `VODKA 0.9.1` / `meshemu v1.5.1`):**
  - Indexed corner mesh-shader emulation (`meshemu v1.5.1`, built without `/arch:AVX2`, +10–12% FPS on Pascal, 64 MB scratch) with automatic System32 bypass on native mesh-shader GPUs (RTX / RDNA2+ / Arc).
  - Tiled VRAM alias pooling (`LARP_ALIAS_TILED_KINDS`), smooth present/copy/sync pacing (`LARP_SMOOTH_*`), 199 promoted replacement shaders, native SEH AMD compiler guard (`VGLALALA/vodka-rdna`), `deVIant-2` particle TDR fixes, and live F10 `Lighting Preset` (`Day / Indoor` & `Night / Contrast` via `ambient-live.txt`).
- **Built-In Offline Shader Precompilation (`SandyPascal.exe`):**
  - New **Tools → Offline Shader Precompilation** dialog (`Balanced` / `Fast` / `Full` modes) with live streaming log and one-click Cancel, using exact gameplay cache/LUID/meshemu parity (`vodka.exe prepare-shaders --console series-s`).
- **Full SandyPascal Stack Preserved:**
  - Native on-the-fly Sandy Bridge / Ivy Bridge AVX1 AOT (`cpu_compat.rs` — no Python image conversion required), native Rust `tequila-sound` audio engine (AVX2+FMA / AVX1 / SSE2 reverb), `larp-recomp` surgical CPU recompilation, `Hybrid38 rage_worker_cap`, cursor-accurate pause map markers (`mapmark.rs`), and interior white firefly & GI ripple suppression (`ambient.rs`, `34fb51b8a0312e82.compute.hlsl`).

### Included from v1.1.4 (Hotfix 5)

- **Restored Full `v1.1.1` FPS & 1% Low on 8 GB / Pascal GPUs + Smooth MVFG 3×/4× Pacing (`cardmem.rs`, `stream6.rs`, `mips.rs`, `host.rs`):**
  - Removed the artificial 512 MiB `Pool::Copies` VRAM cap and 85% / `stream6` double-squeeze on 8 GB cards (scoped strictly to `<= 6 GB` GPUs `< 7 GiB`), keeping active shadow buffers in fast GDDR5/GDDR6 VRAM instead of PCIe RAM (+10% FPS, -17.5 ms p99 on heavy scenes).
  - Restored `48 MiB/frame` mip upload pacing (`mips.rs`), eliminating the 20 MiB CPU `tex/mips/drain` backlog.
  - Kept the dedicated `present_queue` active on Pascal (`PRIORITY_NORMAL`) and RTX (`PRIORITY_HIGH`) so MVFG 3×/4× frames pace evenly (`tardy ≈ 0`) instead of bursting behind `GRAPHICS` (AMD remains disabled for RDNA1/2 stability).
- **Native PC Audio Engine (`tequila-sound`, replaces legacy `AcpHal`/`chad`/`xapu` HLE):**
  - Full port of Tequila's native Rust XMA2 / Opus / convolution reverb subsystem with COM endpoint proxy (auto-stereo fallback, hot-plug recovery, true speaker layout detection), `Pro Audio` MMCSS on the mixer thread (1-decoder cap on `<=16T` CPUs), and the engine output-mutex deadlock fix (`+0x5267747`).
  - Added native **AVX2+FMA / Sandy Bridge AVX1 / SSE2** runtime dispatch in the reverb convolver so Sandy Bridge / Ivy Bridge CPUs run at full SIMD speed without AVX2, and freed the previously reserved audio core back to game threads (`LARP_AUDIO_BUFFER_MS=150`).
- **Interior White Fireflies & Surface GI Ripple Fix (`ambient.rs`, `34fb51b8a0312e82.compute.hlsl`):**
  - Depth-aware 3×3 white firefly despiker in `ambient.rs` `Role::Resolve` + lowered `0.004` dark-interior reflection despiker threshold (preserves real lamps and thin silhouettes).
  - Trimmed 4-neighbor bilateral spatial smoothing for low-history (`<= 4` frames) matte GI + temporal diffuse/specular firefly guards in `34fb51b8a0312e82.compute.hlsl` (0% shader cache break).
- **Fixed 60 Hz DWM FPS Cap on MVFG 3×/4× (`host.rs`):**
  - Restored `Present(0, DXGI_PRESENT_ALLOW_TEARING)` on MVFG + FSR when `LARP_FG_NO_TEARING=auto` (keeping automatic `Present(0, 0)` strictly for Intel XeSS / Issue #17, or opt-in via `LARP_FG_NO_TEARING=1`). Fixes the `v1.1.2 HF5+` bug where forcing `Present(0, 0)` on `present_queue` quantized 4× MVFG on 60 Hz displays down to `60 / 4 = 15 FPS`.

- **Tight-VRAM `< 10 GiB` Guard & Small-Category Protection (`stream6.rs`, `cardmem.rs`, `pager.rs`):**
  - Added 5-tier VRAM usage guard (`stream6.rs`, auto on for `< 10 GiB` GPUs, `LARP_VRAM_GUARD=0` disables) plus an 85% adaptive VRAM budget ceiling in `cardmem.rs` (kept `no_room=0, dropped=0, level=0` and lowered `Copies` peak).
  - Kept proven `budget / 3` (`~2430 MiB` on 8 GB) auto streaming target while adding `16 MiB` small-category protection in `pager.rs` (fixed `4000 MiB > 3977 MiB` disabling 8 GB scaling).
- **Anti-Hitch Bounded PSO Wait & Audio Polish (`pipeline/make.rs`, `audio.rs`, `audio/device.rs`):**
  - Capped per-frame waiting on unseen non-lasting graphics PSOs to **`8 ms`** (`LARP_PIPELINE_WAIT_MS`, default `8`; `inf` restores unbounded waits) while keeping compute/bake/cull pipelines 100% synchronous (`PSO_STALLS = 0`).
  - Added a brief `15 µs` retry on `slot.voice.try_lock()` in `Xma::advance_read()` (slashed `xma_drained` by 86% without delaying WASAPI) plus opt-in `LARP_AUDIO_FORCE_WASAPI=1` for plain WASAPI endpoint fallback testing.
- **Opt-In CPU Tuning (`hooks.rs`, `run.rs`):**
  - Unified `SysDependency` LIFO futex (`LARP_JOB_FUTEX=1`, opt-in so saturated 8C/16T CPUs keep full `thin` worker throughput while `Hybrid38 rage_worker_cap` stays active) and opt-in `ABOVE_NORMAL` process priority (`LARP_PC_PROCESS_PRIORITY=1`, default `normal` so Windows `audiodg.exe` and `dwm.exe` are never starved).
- **UX, Pause Map, Ultrawide & Dusk GI Flicker Fix (`exit_game.rs`, `mapmark.rs`, `settings.rs`, `34fb51b8a0312e82`):**
  - Added native **Exit Game** row to the pause menu (`LARP_EXIT_GAME=0` disables; ported from LMB v0.9.1 / Tequila).
  - Fixed pause map markers lagging behind the cursor (`mapmark.rs`; ported from VK v0.9.2 / Tequila).
  - Added **`3840x1200`** (32:10) ultrawide preset in F10 and launcher auto-detection.
  - Fixed dusk/far trees & water temporal GI flicker and added NaN/Inf radiance guards in `34fb51b8a0312e82.compute.hlsl` (ported from Tequila `87203799`).

### Included from v1.1.3

- **Zero-Underrun Audio Pipeline (`audio/device.rs`, `audio.rs`, `placement.rs`):**
  - **Live-Proven 100 ms WASAPI Buffer Floor:** Raised default `LARP_AUDIO_DEVICE_MS` from `80` to `100 ms`, hooked `IMMDevice::Activate` dynamically plus `IAudioClient` / `IAudioClient2` / `IAudioClient3`, and verified live on Windows 11 with `xaudio2_9.dll` (`XAudio2Create` + `CreateMasteringVoice` → `asked_ms=100, refused=false`).
  - **Eliminated `xma_drained` Voice Dropouts & Core Contention:** Reserved the dedicated audio physical core exclusively for the title's `TIME_CRITICAL` audio mixer threads (moving all 4 `HIGHEST`-priority XMA decoders onto the worker mask so they never starve behind the mixer), added pre-decode on `Xma::enable()` when input packets are already valid, and added a deadlock-free inline emergency decode in `Xma::advance_read()` when a ring drains empty with valid input.
- **Smoother Frame Pacing & Zero-Stall Submissions (`queue.rs`, `dlssfg.rs`, `shadow.rs`):**
  - **Async `larp-submit-release` Worker (`LARP_SUBMIT_RELEASE_ASYNC=1`, default on):** Offloads `release_held` (~4.4 ms/frame) off the single-threaded `larp-submit-ahead` worker while preserving strict per-queue FIFO order (`Queue::held` + `RELEASING`), freeing `larp-submit-ahead` to advance immediately to `wait_thin` and tightening `gpu_frame gap`. Also fixed a missing `WAITING_LEN` update in `wait_now()`.
  - **Eliminated 191–595 ms `dlssfg_ms` Transition Stalls:** Replaced the synchronous `catch_up_unlocked` + 2-second CPU `p.wait()` drain in `dlssfg::present`'s `aside()` fallback with instant queue draining + zero-CPU GPU fence ordering (`graphics_wait_fence`).
  - **Eliminated 10+ ms `OWNED_WRITERS.wait()` Stalls:** Buffer closes `<= 64 KiB` now copy inline under `OWNED_SENDS` (~1–3 µs in L1/L2) instead of deferring off-lock where a preempted `NORMAL` title thread could stall `larp-submit-ahead`.
- **Stricter 8 GB VRAM `Copies` Cap & Universal GPU Labels (`shadow.rs`, `submitzones.rs`, `menu.rs`):**
  - Extended `cardmem::may_place()` enforcement to `Shadow::uploaded_copy()` so excess buffer-object copies spill cleanly to `L0` shared memory instead of overflowing the `384/512 MiB` VRAM cap.
  - Replaced misleading hardcoded `GTX1070Ti async` log tag and `Xeon + 1070 Ti` F10 preset label with neutral `gpu_frame (async)` and `Balanced (8 GB)` / `Сбаланс. (8 ГБ)` (keeps `sandypascal_pc` INI key 100% compatible).

### Included from v1.1.2 (Hotfix 8)

- **AMD RDNA 1/2 Compiler Isolation & Shader Guardrails (`amd_worker.rs`, `amd_branches.rs`, `pipeline/make.rs`, `emit/mod.rs`):**
  - Replaced the in-process `Sleep(INFINITE)` VEH guard (which leaked `amdxc64.dll`'s internal driver lock and caused 1% CPU hangs on `32.0.21045.35002`) with a **crash-isolated out-of-process compute PSO compiler pool** (`sp-amd-compile-worker`, AMD-only, `LARP_AMD_OUT_OF_PROCESS=0` disables). When `amdxc64.dll` throws `0xc0000005`, only the child exits — freeing all driver locks instantly, persisting the bad key to `warm-bad.txt`, and respawning a clean worker with zero hangs.
  - Ported `amd_branches.rs` (`branch_on_plain_conditions` + `fold_ped_search` for `dd24ff46af3ae6ee`) and AMD-only safe float opts (`FAST_FP | FAST_MUL_LEGACY` off by default on Radeon; `LARP_AMD_FAST_FP=1` opts back in) from `kazin1898/Larp-Navi` (GPL-3.0-or-later) with **bit-exact zero change on NVIDIA and Intel**.
  - Disabled the second `DIRECT` `present_queue` by default on AMD (`LARP_DEDICATED_PRESENT_QUEUE=1` opts in) to prevent first-frame RDNA 1/2 cross-queue `0x887A0006` TDRs while keeping MVFG tear-free (`Present(0, 0)`).
- **Pascal GPU Frame Pacing & Proactive 8 GB VRAM `Copies` Cap (`host.rs`, `cardmem.rs`, `memory.rs`):**
  - Lowered `present_queue` priority from `HIGH` to **`NORMAL`** on non-DXR / Pascal GPUs so MVFG stays decoupled (`drops = 0, tardy = 0`) without triggering mid-draw GPU preemption stalls against `GRAPHICS` (Turing/RTX/Arc keep `HIGH`).
  - Added a proactive VRAM ceiling for `Pool::Copies` on `< 10 GiB` budget GPUs (`384 MiB` on 6 GB class / `512 MiB` on 8 GB class, `LARP_COPIES_CAP_MB` overrides) and early idle trimming so shadow copies never swell to `1+ GiB` and push `AliasPool` bursts into `level = 2` / `no_room > 0`.
- **Unlocked F10 Upscaler Selection in Launcher (`launcher/app/src/portable.rs`):**
  - Stopped exporting `LARP_UPSCALER` / `LARP_UPSCALER_SCALE` environment variables on fresh installs (which locked F10's Upscaler rows on RTX/GTX/AMD); now seeds `upscaler_mode` losslessly into `settings.ini` only when absent and leaves `upscaler` unlocked (auto-selecting DLSS on RTX or FSR elsewhere).
- **Included from Hotfix 6–7:** Full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`), `20 MiB/frame` mip pacing, `900 ms` XMA hold, fixed 8 GB `PrettyLow` preset, AMD 1M portable descriptor heap, and skipping NVIDIA `191ecaed` / RDNA 3/4 glass prepass on AMD.

### Included from v1.1.2 (Hotfix 1–5)

- **Dedicated High-Priority Present Queue & True GPU-Anchored MVFG / FSR Frame Generation (`host.rs`, `dlssfg.rs`):**
  - Decoupled swap-chain presentation onto a dedicated **`D3D12_COMMAND_QUEUE_PRIORITY_HIGH`** `DIRECT` queue (`LARP_DEDICATED_PRESENT_QUEUE=0` disables; automatically bypassed for Streamline DLSS-G, Intel XeSS FG, and `LARP_ONE_QUEUE=1`) with tear-free `Present(0, 0)` flips.
  - Added a 3-slot `COMMON`-state `Pictures` ring and a GPU-fence-anchored `pacer()` (`SetEventOnCompletion`) so generated frames (`Gen(0)`, `Gen(1)`, `Kept`) flip evenly on screen while the next title frame renders in parallel on `GRAPHICS` — fixing MVFG 3×/4× burst overwrites and `tardy` swapchain stalls on GPU-bound cards.

- **Restored `NO_HAZARD` Sparse Tile Speed & Startup Shadow Preset Fix (`sparse.rs`, `settings.rs`):**
  - **Eliminated `v1.1.2` `tile_sig_us` / `tiles` Stutter & FPS Drop:** Partitioned `unmaps` and `maps` whenever `LARP_SPARSE_NO_HAZARD=1` so streaming `MAP` batches on NVIDIA/AMD always keep `D3D12_TILE_MAPPING_FLAG_NO_HAZARD` instead of stalling behind mixed `NULL` unmaps (fixing `700–893 ms` per-window `tile_sig_us` stalls and `10–11 ms/f` `tiles` spikes while keeping mixed batching on Arc/legacy GPUs).
  - **Immediate Startup `shadow_rendering` Apply:** Explicit `shadow_rendering` choices in `settings.ini` now apply via `set_live()` at startup without requiring an F10 preset toggle.

- **Zero-Regression Stability Fixes & Retained CPU/Build Wins (`portable.rs`, `host.rs`, `draw.rs`, `run.rs`, `larp-recomp`):**
  - **Black Screen Fixed:** Permanently disabled automatic non-DXR RT compute pass skips (`LARP_SKIP_UNBUILT_RT=0`, `LARP_SKIP_RT_SHADOW_PREP=0`, `LARP_SKIP_DEAD_RT=0`) so Pascal GPUs never blank the 3D scene.
  - **Fast-Driving Stutters Fixed:** Restored `LARP_PRELUDE_UPLOADS=small` (`256 KiB`) with the fast `last_dst_raw` barrier dedup path so large streaming heap/tile bursts stay on the async copy queue instead of stalling the graphics prelude list.
  - **Model Flickering & Cache Churn Fixed:** Restored `LARP_RECOMP_TUPDATE_OPT` / `LARP_ANIM_LPT_PRIO` to opt-in (`0` by default) and `TransientTableCache` to `128` sets (`32` probes / `20%` cold bypass) while keeping fast AVX1 first-record checks, native **AVX1 / SSE2** SIMD kernels in `larp-recomp` (`core_rt.rs`, `alloc.rs`), bounded GPU profiler (`LARP_GPU_PASS_PROFILE=1`), and parallel **ThinLTO** fast release builds.

- **Controls, HUD Prompts & Classic PC Numpad Flight (`mnk.rs`, `stock-controls.txt`, `launcher`):**
  - Fixed vehicle HUD prompts falling back to circular Xbox `(X)` icons and blocking vehicle `X` actions when `Handbrake = Space` claimed the sole `Space` key on `X` (`X = Space, X` now keeps PC `[X]` working in cars while `Space` stays Handbrake), and excluded `VehicleRadio` (`Q`) from car fire prompts.
  - Added full classic PC Numpad aircraft controls: **`Num8`/`Num5`** pitch (with `Shift`/`Ctrl` TKL fallback and `VK_CLEAR` NumLock-off safety for `Num5`) + new **`AircraftRollLeft` (`Num4`)** and **`AircraftRollRight` (`Num6`)** alongside `A`/`D`, plus mouse-wheel reversal/hitch-gap fixes, startup bad-line recovery, `AutoPadLayout` preservation on single-key rebinds, and launcher Controls UI fixes (removed invalid `toggle` SprintMode, added `auto` Prompts & aircraft roll/camera keys).
- **Windows 11 `IAudioClient3` WASAPI Floor, Lock-Free XMA Audio & Jitter-Aware MVFG (`audio/device.rs`, `audio.rs`, `dlssfg.rs`, `xma.rs`):**
  - Hooks both **`IAudioClient::Initialize` (slot 3)** and **`IAudioClient3::InitializeSharedAudioStream` (slot 20)** (`LARP_AUDIO_DEVICE_MS=80` default, configurable `0..=200 ms` in Engine & Audio) at **0% CPU cost** so Windows 10/11 `xaudio2_9.dll` shared streams actually honor the hardware buffer floor (adapted from `recompdev/tequila`, GPL-3.0-or-later).
  - Keeps APU XMA buffers resident in RAM (`LARP_AUDIO_LOCK=1`, capped at 256 MiB), switches `Block::inputs` to `RwLock` without churning `HEAP_EPOCH` on every XMA frame (`xma_busy` false positives eliminated), adds single-bit atomic context flags and native **4-wide AVX1 `f64`** XMA IMDCT butterflies (`xma.rs`), and adds a 25th-percentile `recent_floor` in `dlssfg.rs` to slash `MVFG LATE` drops under frame jitter.
- **Off-Frame Heap Release, Batched Sparse Tiles & Smoother 1% Low (`heaps.rs`, `sparse.rs`, `residency.rs`, `pieces.rs`, `pipeline/make.rs`, `dlssfg.rs`):**
  - Eliminates synchronous 128 MiB D3D12 heap destruction on the frame/submit thread under low RAM (adapted from VODKA v0.9.1 / Tequila `2fa71e6d`).
  - Batches mixed NULL + backing-heap `UpdateTileMappings` into a single call per resource, moves dead-buffer expansion off the registry lock, adds a lock-free `PendingKeys` residency filter and O(1) `FreeUnits` skip (`e90cf957` / `b590b182`).
  - Keeps >= 2 pipeline compile workers active when commit headroom is >= 4 GiB (fixing 500+ ms transient PSO stalls on 16 GB RAM PCs) and widens MVFG pacer jitter headroom to slash `LATE` frame drops.
- **Visible Falling Precipitation & Dynamic Weather Overhaul (`rain.rs`, `weather.rs`, `hooks.rs`):**
  - Ports `PRECIPITATION_TAGS` intensity floors (`0.2–1.0`) so rain visibly falls in the air alongside wet surfaces, plus `weather_mutex` synchronization, stuck-lock recovery, and smooth 2-minute weather transitions (adapted from `recompdev/tequila` & `larp-more-better`, GPL-3.0-or-later).
- **Smart Startup Shader Precompilation (`portable.rs`, `main.rs`, `ui`):**
  - Native hardware-mesh NVIDIA RTX GPUs (`>= 8 GB VRAM`) now default to full startup precompilation (`LARP_LAZY_PIPELINES=0` with lean `drawn` RAM preload on `<= 20 GB RAM`) instead of compiling pipelines during map traversal.
  - Added a **Startup Shader Precompilation** selector (`auto` / `full` / `lazy`) in **Engine & Audio** so any hardware tier can choose full precompilation or fast startup.
- **Included from v1.1.1:** Surgical Rust recompilation (`crates/larp-recomp`, 55+ functions with native Sandy Bridge AVX1/SSE4.2 SIMD), Dead-YMM/Dead-EFLAGS AOT compiler optimizations, `48 MiB/frame` mip upload pacing, RTSS-proof software-composited WebView2 launcher, Ultrawide `3440×1440` fix, and isolated Legacy D3D12/Wave64 profile.

## Quick start

1. **[Download and extract SandyPascal-v1.1.3-win64.zip](https://github.com/alerthw/SandyPascal/releases/download/v1.1.3/SandyPascal-v1.1.3-win64.zip)**, then run `SandyPascal.exe`. Keep `runtime/` and `sp-probe.exe` beside it. No administrator rights required.
2. **Connect your local title folder.** Studio detects valid local installations automatically, or you can select the folder manually under **Profile**.
3. **Click Play.** Use **F9** for the performance overlay and **F10** for the in-game settings menu. Language selection (**System**, **English**, **Русский**) applies to both the launcher and the F10 overlay.

## System requirements & controls

| Component | Support |
| --- | --- |
| OS | Windows 10/11 x64 with [Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) |
| CPU | x64 with AVX + SSE4.2 (`Auto` selects native execution or AVX1 AOT translation) |
| GPU | DirectX 12 with Enhanced Barriers, Shader Model 6.6 & Wave32 (`Auto` selects native mesh shaders or emulation), plus isolated **Legacy (Wave64 / Old D3D12)** fallback for older D3D12 12_0 GPUs |
| Profiles | Automatic, Performance, Balanced, Quality, and Custom |
| Hotkeys | **F9** performance HUD · **F10** settings overlay |

## Storage & troubleshooting

- **Local data:** Profiles, settings, logs, caches, and local saves live under `%LOCALAPPDATA%\SandyPascalEdition` (and existing `%LOCALAPPDATA%\Vodka-SandyPascal` profiles are detected automatically with pre-launch backup).
- **DirectStorage recovery:** Use **Tools → Clear DirectStorage Cache** to clear only `cache/dstorage` without touching compiled shader caches or saves.
- **Bug reports:** Open an [Issue](https://github.com/alerthw/SandyPascal/issues/new) with your Windows version, CPU, GPU, driver version, and sanitized log excerpts. Never upload copyrighted files, saves, or personal paths.

<details>
<summary><b>Build from source</b></summary>

Requirements: PowerShell, Rust MSVC x64 toolchain, Visual Studio C++ Build Tools, and Windows SDK with `dxc.exe`.

```powershell
./Build.ps1 -Dependencies ./dependencies/runtime -ViceHook ./dependencies/hook
cd launcher
cargo test --locked -p sandypascal-launcher
```

</details>

## License & Attribution

Licensed under **GNU GPL v3.0 or later** — see [LICENSE](LICENSE) and [ATTRIBUTION.md](ATTRIBUTION.md). All trademarks and copyrights belong to their respective owners.
