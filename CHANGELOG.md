# SandyPascal 1.0.7 Beta — Universal GPU/CPU, Zero-Leak VRAM & Bilingual F10

Windows x64 portable update (`SandyPascal-v1.0.7-win64.zip`). No game files. Keeps full compatibility with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## Install

Extract the entire `SandyPascal-v1.0.7-win64.zip` into a fresh folder and run `SandyPascal.exe` (or update automatically via the launcher's built-in updater). Existing caches, profiles, and saves under `%LOCALAPPDATA%\SandyPascalEdition` are preserved automatically.

This release is distributed as a clean portable ZIP (no C# self-extractor) alongside `FILES.sha256` and `SHA256SUMS.txt`.

## Universal GPU & Mesh Shader Routing

- **Single-step corner `meshemu` for non-mesh GPUs:** Bundles `d3d12.dll` + `meshemu/tools` (`meshemu-conv.exe`, `dxcompiler.dll`, `corner.txt`, `batch.txt`, `skip.txt`, `wave-reads-all.txt`) for GPUs without hardware Mesh Shaders (NVIDIA Pascal GTX 10 / P106, AMD Polaris RX 400–500, AMD RDNA 1 RX 5000).
- **Strict auto-bypass on native Mesh Shader GPUs & Wine/Proton:** `larp-gpu::meshemu` probes hardware `D3D12_FEATURE_D3D12_OPTIONS7` (`MeshShaderTier`) against `System32\d3d12.dll` and checks for Wine/Proton (`ntdll!wine_get_version`). Modern GPUs (RTX 20–50, GTX 16, RX 6000–9000, Intel Arc A/B) and Linux/Proton (`vkd3d-proton`) automatically bypass the proxy (`LARP_MESHEMU=0`).
- **Fixed `SP_MESH=emulated` inversion bug:** Explicit `emulated` selection on native Windows now properly enables `meshemu`, while `native` strictly disables it.

## VRAM / RAM Leak & Ultra Crash Fix

- **High VRAM Residency Priority for 8 GB GPUs (`Darner PR #1180` / `Vodka Continued d4c75bad`):** Sets `D3D12_RESIDENCY_PRIORITY_HIGH` on the 174 MiB `FedHeap` (`LARP_RESIDENCY_TITLE_HEAP`, default ON), card-local `heaps::Kind::Card` buffer heaps, and committed render-target/depth-stencil textures so Windows does not evict per-frame shader data to PCIe system RAM when an 8 GB GPU approaches budget (prevents up to ~30% FPS loss on full 8 GB cards).
- **3× faster pipeline warmup on 16 GB RAM & CPU/Submit micro-optimizations (`Vodka Continued 1.1.0–1.1.2`):** Lowered critical physical RAM single-worker throttle floor from `1.5 GiB` to `768 MiB` (keeping 3 active compilers when commit headroom is healthy), removed per-call `Vec` allocations in `descriptor::copy`, added `(list_id, heaps, gpu)` fast path in `draw::State::{view_shifts, heap_buffers}`, added lock-free `samplers::places` fast path, reused `lander` and `renderopt::reap` buffers, and prepared `thin::translate` + `Build.ps1` for ThinLTO & LLVM PGO.
- **Fixed `+360 MB/min` `committed_mb` & `+26 MB/min` `Pool::Bind` race-condition leak (`thin.rs`):** Eliminated a concurrency leak introduced in Hybrid 24 where `defer_submission()` woke Thin translator workers (`WORK.notify_all()`) and then raced them with redundant `reserve_back()` calls, while `Recording::run()` dropped the duplicate `Box::into_raw(Box<List>)` pointer on the floor when `inner.back != 0` (~400 leaked `HostList` + `ID3D12GraphicsCommandList` objects per minute, exhausting Windows commit/pagefile after ~25–30 minutes). Added `Recording::install_back()` + `recycle_back_list()` so duplicate backing lists are always returned/dropped, and skipped redundant `reserve_back()` under `LARP_ASYNC_PRESENT=1` (and ordered it before `WORK.notify_all()` when off).
- **Fixed `+75 MB/min` `Pool::Bind` linear VRAM/RAM leak:** Added bounded `CardConstPool` (32 MiB) and `IndirectSparePool` (32 MiB) in `larp-gpu::host`, returning idle `HostList` constant and indirect-arg buffers on `clear()` and `Drop` (and lowering `SPARE_MOST` from 128 MiB to 64 MiB). Prevents 16 GB RAM commit exhaustion (`0x8007000E` `E_OUTOFMEMORY`) during long sessions or preset switches.
- **OOM-safe High/Ultra F10 presets + live mip re-trim:** Capped Ultra preset draw/crowd/traffic at `100%`, water reflections at `1024×512`, `tex_lod_scale_global` at `1`, `max_tex_upgrades_per_frame` at `20`, and volumetrics at `high`; committing staged F10 changes triggers immediate `larp_gpu::mips::request_retrim()` and `ambient::reset_sky()`.
- **Universal `LARP_KEPT_MIPS_MB` caps (fixes Issue #4 & #1):** Caps retained mips to `64 MiB` on **all** `<= 6 GB` VRAM GPUs (including Intel Arc A380 6 GB, GTX 1060 / P106-100 6 GB, RX 570 4 GB — preventing the 264 MB free RAM -> 4.2s relay stall -> `0x887A0005` TDR crash), `128 MiB` on `<= 16 GB` RAM / `<= 8 GB` VRAM systems, and `256 MiB` on higher-memory rigs.

## Reflections, Preload & Mid-Game Stutter Fixes

- **Clean reflections (no 8×8 cubes or rainbow glare):** Enabled `RayMiss` sky-miss filtering and daytime interior filtering in `ambient.rs`, added acid/magenta/cyan garbage clamps, enabled `LARP_AMBIENT_CHROMA_SCRUB=1` by default, moved `reflection_quality` to restart-only, and added a live Day/Night `lighting_preset` in F10.
- **Zero blurry/foggy missing-geometry frames during PSO compilation:** Disabled unsafe `LARP_ASYNC_SHADOW_PSO` by default (it previously skipped `rts=0` camera depth-prepass PSOs) and lowered the `drawn-pipelines.txt` preload RAM floor from `2 GiB` to `1 GiB` so transient Windows cache dips never abort world PSO preloading.
- **Startup & CPU improvements (fixes Issue #7, #3, #6):**
  - Ported `view_constants_written` hook to prevent random ~5-second startup `int3` (`0x80000003`) crashes.
  - Enabled `LARP_USER_EVENT=1`, `LARP_USER_SEMAPHORE=1`, `LARP_TEXTURE_AT_CACHE=1`, `LARP_ADAPTIVE_MIP_LIMITS=1`, `LARP_PSO_PREBIND=1`, and background `larp-mip-maint` worker across all profiles.
  - Tuned 4C/8T (Ivy Bridge i7-3770K, Xeon E3-1240 v2) and 8C/16T thread/worker budgets so 16 GB RAM systems stay smooth without 100% CPU lockups.
  - Launcher cleans up orphaned `meshemu-conv.exe` processes before creating `latest.log`.

## Bilingual F10 In-Game Menu (English / Русский)

- The in-game **F10** settings overlay (Graphics, Advanced, Controls, presets, inspector, status pills, footer hints) now supports both **English** and **Russian**, following the launcher's language selector (`LARP_LANG=en|ru`) or automatically detecting the Windows UI language (`GetUserDefaultUILanguage()`).
