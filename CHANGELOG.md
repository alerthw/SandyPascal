# SandyPascal 1.0.7 Beta — Universal AVX1 + Pascal, Smooth MVFG, Zero-Leak VRAM & Complete Telemetry

Windows x64 portable update (`SandyPascal-v1.0.7-win64.zip`). No game files. Keeps full compatibility with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## Install

Extract the entire `SandyPascal-v1.0.7-win64.zip` into a fresh folder and run `SandyPascal.exe` (or update automatically via the launcher's built-in updater). Existing caches, profiles, and saves under `%LOCALAPPDATA%\SandyPascalEdition` are preserved automatically.

This release is distributed as a clean portable ZIP (no C# self-extractor) alongside `FILES.sha256` and `SHA256SUMS.txt`.

## Hybrid 36.1 — Release Integrity, Launcher Parity & Ultrawide Fix

- **Restored complete telemetry package in release ZIP:** Re-bundled `runtime/mods/ViceHook.dll` (v0.13.0, SHA-256 verified), `runtime/mods/SandyTelemetry.asi`, and `telemetry/*` licenses via automated `Release-Pack.ps1` with strict manifest assertions so no release asset can ever ship incomplete.
- **Full `SandyPascal.exe` launcher parity with Hybrid 34.1–36:** Updated `launcher/app/src/{portable.rs, main.rs}` so GUI launches now match all verified runtime flags: zero-crackle audio (`LARP_XMA_WORKERS=4` on 6T+, `LARP_AUDIO_BUFFER_MS=300`, `LARP_AUDIO_PRIORITY=1`, `LARP_DSP_PRIORITY=15`), smooth MVFG & async present (`LARP_ASYNC_PRESENT=1`, `LARP_DEDICATED_PRESENT=1`, `LARP_SUBMIT_COALESCE_SIGNALS=1`, `LARP_MVFG_PACER_SMOOTH=1`, `LARP_GPU_FRAME_MS=1`), balanced `in_world_pipeline_workers=2` on 6C–9C CPUs, and Hybrid 35–36 flags (`LARP_LOCK_SHARD=1`, `LARP_STREAM_SPEED_RULE=soft`, `LARP_D16_BIAS=1`, `LARP_SHED_DXIL=1`, `LARP_AMBIENT_WHOLE=1`, `LARP_HEAP_SCATTER=1`).
- **Broad AVX1 CPU compatibility (`-C target-cpu=sandybridge -C target-feature=-pclmulqdq`):** Keeps full AVX1 + SSE4.2 + POPCNT performance while avoiding illegal-instruction traps on entry-level Sandy/Ivy Bridge CPUs (Core i3-2100/3220) that lack `PCLMULQDQ`.
- **Ultrawide 21:9 & translated image fix (`PascalVODKA PR #6`):** `larp-ultrawide` now recognizes `.ivb`-extended PE images (`SizeOfImage` matching known build start), added `3440x1440` and `2560x1080` choices to F10/launcher resolution selection (matching `ui_plane` `5160x2160` / `5120x2160`), and removed restart-only `tessellation` / `tree_tessellation_enabled` from live F10 `PRESET_KEYS` so preset switches remain 100% live-safe.

## Hybrid 36 — Vodka Continued 1.1.2 Lock/Heap/Retire Pack & PascalVODKA 0.9.17 Whole-Colour Shadows

- **Whole-colour ambient shadows (`ambient.rs`, `LARP_AMBIENT_WHOLE=1` default):** Replaces per-channel `max(was, found)` with luminance-based whole-colour raise (`was + found * saturate(1.0 - dot(was, LUMA) / max(dot(found, LUMA), 1e-6))`) and adds a fast-path depth-AO skip when probe luminance already clears the floor, eliminating dark-red daytime shadows on sunlit ground.
- **Lock-free `LineWait` submission (`host.rs`, `host/sendprep.rs`):** Releases the submission lock before blocking on `relay_wait(WHY_MOST)` or when no follow-up split group needs continuity, preventing `CardWait <-> LineWait` stalls against `Present()` settle and landing helpers.
- **Off-lock mip eviction (`mips.rs`):** Drops evicted `Arc<Hosted>` textures after releasing the `MIPS` mutex, preventing COM/driver retirement stalls during frame submission and mip maintenance.
- **Span-bounded heap allocator (`heaps.rs`):** Tracks `span_limit` per placed-buffer heap with `fullest_fit` early-skip to eliminate repeat `BTreeMap` scans of fragmented heaps.
- **Zero-alloc retirement, pending release & idle texture storage trimming (`host.rs`, `host/sweepfree.rs`, `shadow.rs`, `cardmem.rs`, `heapfeed.rs`, `texevents.rs`, `rt.rs`, `poolheap.rs`):** Reuses vector storage in `take_finished`; pops single `sweepfree` batches directly; reuses `Pending::set` without allocating `FastSet` under lock; trims oversized idle `HostList` texture maps after 192 sparse resets; skips live `texheap` lock on decisive `may_grow`; defers `heapfeed` scratch growth on covered overlap uploads; trims loaded mip wait queues to capacity 1; batches `rt::built` `MAP` lookups under a single read lock with cached scratch shadow lookup; retires alias-pool tile mappings safely after `geometry_tiles_sent()`.

## Hybrid 35 — Pascal MeshEmu Throughput, Sharded Locks & High-Speed Streaming

- **Pascal `meshemu` throughput:** Increased `meshemu::JOBS` from `256` to `512` (halving `ClampAfter` UAV barriers across indirect corner draws), enabled `meshemu/fast-nn.txt` (integer math for neural-network layers on GPUs without Tensor Cores) and `batch.txt` (`128 128`), plus opt-in `.off` toggles (`skip-nn.txt.off`, `skip-shadows.txt.off`, `skip-slow.txt.off`).
- **64-shard `GlobalTableGate` (`LARP_LOCK_SHARD=1`) & `LARP_STREAM_SPEED_RULE=soft`:** Replaces single global table lock contention and throttles rapid high-speed driving mip-band spikes (`RVA 0x4FC_AB50`).
- **Stack-batched legacy barriers, `D16_S8` depth bias (`LARP_D16_BIAS=1`) & `WATCH_FRAMES=2`:** Eliminates heap allocations in legacy `list::barrier()`, scales `D16_S8` depth bias ×256, speeds nearby texture promotion 4×, and locks `tessellation` / `tree_tessellation_enabled` to `When::Start`.

## Hybrid 34 / 34.1 / 34.2 — Race-Free SwapChain, Smooth MVFG Pacing, Zero-Crackle Audio & Zero-Wait Preload

- **Fixed `DXGI_ERROR_DEVICE_HUNG` (`0x887A0006`) / `nvlddmkm 153` SwapChain race:** `dlssfg::present()` (on every `false` handback to `host.rs` — menus, pause, cutscenes) and `dlssfg::before_resize()` now drain `SWAPCHAIN_PRESENT_LOCK` so `host.rs` never accesses `GetCurrentBackBufferIndex()` / `Present()` concurrently with `larp-frame-pacer`.
- **Smooth GPU-offset MVFG pacing (`dlssfg.rs`, `cardzones.rs`, `mvfg.rs`, `fsr.rs`):** Measures real MVFG GPU time via `PresentTimes::poll` EMA to eliminate 7/20/33 ms sawtooth pacing; moves `SwapChain::Present()` out of `PRESENTING`; promotes `larp-frame-pacer` to `THREAD_PRIORITY_TIME_CRITICAL` unmasked; applies LarpCity `#1430` catch-up pacing and camera-cut FG guard; trims redundant MVFG UAV barriers.
- **Zero-crackle XMA audio (`audio.rs`):** Reduced active XMA worker sleep from `2 ms` to `1 ms` (cut `xma_drained` 5× from `1.11%` to `0.215%`, `0` DSP late) with balanced CPU thread budgets.
- **Zero-wait startup preload & NVIDIA driver fixes (`make.rs`, `blobs.rs`, `pipeline/host.rs`, `rt.rs`):** `TIER_DRAWN` preload checks `avail_commit` instead of aborting on transient `avail_phys` dips (`0` skipped blobs, `0.0 ms` in-world `pso_wait_ms`); zero-copy cached blob loading; 256-stripe NVIDIA first-bind PSO lock (RTX 50xx crash guard); 3D `DispatchMesh(x, y, z)` and mixed RT BLAS→TLAS batch splitting; bundled `Fix-Nvidia-Shader-Heap-Admin.cmd` (1 GiB shader heap).

## Hybrid 32 / 32.1 / 33 — Universal GPU/CPU, High VRAM Residency, Zero-Leak VRAM & Bilingual F10

- **Single-step corner `meshemu` for non-mesh GPUs with strict auto-bypass:** Automatically activates on Pascal / Polaris / RDNA 1 and strictly bypasses on native Mesh Shader GPUs (RTX 20–50, GTX 16, RX 6000–9000, Intel Arc A/B) and Wine/Proton (`ntdll!wine_get_version`). Fixed `SP_MESH=emulated` inversion.
- **High VRAM Residency Priority for 8 GB GPUs (`Darner PR #1180`):** Sets `D3D12_RESIDENCY_PRIORITY_HIGH` on the 174 MiB `FedHeap` (`LARP_RESIDENCY_TITLE_HEAP`), card-local buffer heaps, and committed RT/DS targets.
- **Zero-leak VRAM/RAM (`thin.rs`, `host.rs`, `menu.rs`):** Eliminated both the `+360 MB/min` `thin::reserve_back()` race leak and the `+75 MB/min` `Pool::Bind` leak; made High/Ultra F10 presets OOM-safe with immediate `mips::request_retrim()`; applied universal `LARP_KEPT_MIPS_MB` caps (`64` / `128` / `256 MiB`, fixing Issue #4 Intel Arc A380 TDR and Issue #1).
- **Clean reflections & Bilingual F10 (English / Русский):** Added `RayMiss`/interior 8×8 checkerboard & acid/magenta/cyan scrubbers, restart-only `reflection_quality`, live Day/Night `lighting_preset`, `view_constants_written` startup guard, and full EN/RU localization in the F10 overlay (`LARP_LANG=en|ru` or Windows UI language).
