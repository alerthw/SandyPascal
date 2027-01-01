# SandyPascal Studio v2.0.2

Hotfix for `v2.0.1` — **no shader cache rebuild required** when upgrading from `v2.0.0` / `v2.0.1`.

- **Full `v1.0.7` / `v1.1.4` CPU Sync & Submission Stack Restored:**
  - Ported `waits.rs` lock-free user-space `UserSem` + auto-promoting `ShadowEvent` (`WaitOnAddress` / `WakeByAddressSingle`) and all 11 Win32 sync exports (`CreateEventA/W`, `SetEvent`, `ResetEvent`, `CreateSemaphoreW/ExW`, `ReleaseSemaphore`, `CloseHandle`, `WaitForSingleObject/Ex`, `WaitForMultipleObjects`, `LARP_WAIT_PROFILE`), while keeping `v2.0.x` `skip_task_yield_at` / `RecordingTask` / `framewaits::title_sleep`. Conservative default spins (`LARP_USEM_SPIN=48`, `LARP_TC_SPIN_US=15`, `LARP_TC_TARGET_SPIN_US=10`, `LARP_HOT_EVT_SPIN_US=0`) cut kernel storm overhead without burning idle CPU.
  - Restored `LARP_SUBMIT_RELEASE_ASYNC=1` (`larp-submit-release` worker), `LARP_SUBMIT_AHEAD_COALESCE_RELEASE=1`, and `LARP_SUBMIT_COALESCE_SIGNALS=1` (`Work::Signal` FIFO coalescing across same-queue `Work::Lists` in `submitahead.rs` + `queue.rs`).
  - Restored `LARP_THIN_CHUNK=2048` (16 KiB, `128..=8192` override in `thin.rs`) to cut chunk handoffs and mutex contention vs `v2.0.x`'s `384`.
  - Restored `tune_threads(8, 16, _)` to `(6, 7)` (fixing `v2.0.1`'s `thin=5` regression: `-1.83 FPS`, `thin_wait 29.5 -> 48.3 ms`) and switched `LARP_THIN_PRIORITY` to `demand` (steady `NORMAL`, `+1` priority inheritance only when a submission is blocked on a list).
  - Restored `LARP_SKIP_SHADOW_MESH=pascal` on Pascal / legacy GPUs (live F10 `shadow_rendering` override preserved).
  - Removed dead `LARP_AUDIO_REALTIME=1` (while keeping `v2.0.1`'s `tequila-sound` `MANY=4` / `HIGHEST` / `250 ms` buffer improvements).
- **Fixed MVFG Frame Generation on `Game Default (TAAU)`:** restored native `CS_TAA2_Resolve` depth + motion vector capture (`pipeline.rs`, `draw.rs`, `dlssfg.rs`) so `MVFG` works again even with `upscaler = off` (`TAAU`), matching `v1.1.4`. Also fixed the F10 status string (`dlssfg.rs:408`) that hardcoded `"FSR generates..."` when `MVFG` was active.
- **Softer Preset LODs (Background Car Wheels):** raised `lod_scale` floor from `0.25` to `0.5` on `PrettyLow`/`SandyPascalBoost`/`Low` and lowered `small_cull_threshold` (`4 -> 2` on `PrettyLow`/`Boost`/`Low`, `2 -> 1` on `SandyPascalPc`) so distant vehicles keep rounder wheels.
- **Launcher:** bumped version to `2.0.2`.

---

# SandyPascal Studio v2.0.1

Hotfix for `v2.0.0` — **no shader cache rebuild required** when upgrading from `v2.0.0`.

- **Fixed `0xc0000005` crash at `title+0x3eaf1f3`:** installed bounds guard `hook_weather_preset_from_hash` on `title+0x3eaf1d0` checking `idx < type_count` (with safe `ReadProcessMemory` reads) so unknown weather hashes (e.g. `0xa8`) leave `*out = 0` instead of dereferencing `types_ptr + 0x37ffffffc8 + 0x30`.
- **Fixed `weather_override -> auto` reset:** `APPLIED_WEATHER_OVERRIDE` is cleared only after `on_mission == 0 && active_presets == 0` and calling `clear_forced_weather()`.
- **Full Native Snow (`F10 -> Mods -> Snow (Leonida)`):** ported `IkBrian/VI-Snow` (MIT) into `runtime/apps/larp/src/snow.rs` — enables the game's unused snow renderer across Vice City and converts rain/drizzle into falling snow, with complete restore on toggle off.
- **Zero-Stutter Audio (`tequila-sound`):** raised default decoder priority to `THREAD_PRIORITY_HIGHEST`, lowered wake threshold `MANY` from `12` to `4`, raised Auto `LARP_AUDIO_BUFFER_MS` from `150` to `250`, and enabled `LARP_AUDIO_REALTIME=1` (places 1 decoder in Windows `Pro Audio` strictly below the mixer on `<= 16T` CPUs).
- **Stutter & 16 GB RAM Fixes (`Vodka Continued 1.1.5` `PR #935` + log audit):** raised `LARP_PRELOAD_DRAWN_FLOOR_MB` from `1152` to `1536` (`1.5 GiB`) and reduced 8C/16T `tune_threads` `thin` workers from `7` to `5` (`(6, 5)` instead of `(6, 7)`) to cut `thin_wait_ms >= 20 ms` contention (`533/599` hitches in `v2.0.0` logs).
- **Launcher:** bumped version to `2.0.1`; `cache_needs_v2_rebuild` now checks `!starts_with("2.")` so `v2.0.0` users are not prompted to rebuild shaders again.

---

# SandyPascal Studio v2.0.0

Main release built on **PascalVice v0.9.22** (`VODKA 0.9.1` + `BudgetVice 1.0.0` + `meshemu v1.5.1`) with the full SandyPascal stack (`cpu_compat` AVX1 AOT, `larp-recomp`, `tequila-sound` AVX1/SSE2 reverb, localized F9/F10 overlays, and Studio launcher).

> **Shader cache rebuild required once:** upgrading from `v1.1.x` requires running **Tools -> Offline Shader Precompilation (`Balanced`)** once (launcher displays a one-time notice banner until completed).

### Highlights in v2.0.0
- **Full `v1.1.4` Control System Restored (Beta 4):** `mnk.rs`, `menumouse.rs`, `mouselook.rs`, `native_actions.rs`, `vehicle.rs`, `launcher/stock-controls.txt`, smooth analog LMB/RMB workout release, phone/radio/minigame bindings, and `V`/`Q`/Mouse5 parity.
- **Prompts Bug Fixed (`#25`):** `EngineConfig::default().prompts` changed from `"keys"` to `"auto"`. `LARP_PROMPTS` is only set when explicitly overridden (`keys`/`xbox`/`playstation`); `"auto"` respects `bindings-gtav.ini`. Saving `Prompts` from the launcher now syncs `bindings-gtav.ini`.
- **AMD RDNA1/RDNA2 Fix (`#21`/`#22`/`#19`):** restored `LARP_PRESENT_QUEUE=0` automatically for AMD adapters (`0x1002`) in `portable.rs` alongside `wave_size = 32` pinning (`lower.rs`) and `meshemu v1.5.1`.
- **Opt-in GPU Hang Workaround:** added `hang_workaround` (`off` / `light` -> `LARP_MESH_INDEXED=0`) in Engine settings (per `PascalVice v0.9.24` 0x887A0006 testing).
- **Black Blotches, Barriers & Stability:** zeroed D3D12MA VRAM heaps (`shim.cpp`), `cap_gloss` NaN fallback -> `safe_room` (`ambient.rs`), `LAYOUT_COMMON | 18 | 24` barrier typo fix (`barriers.rs`), and `rt::drop_unbuilt()` on non-DXR 1.1 (`rt.rs`).
- **Rain Flow Fix (tequila v1.1.0):** `blend_rain` gates dry->wet onset at `interp >= 0.30` and clears wet->dry by `0.70` so rain never falls under clear sky.
- **RAM & Swap Reduction (16 GB PCs):** `drivercache.rs` retrims mapped DXCache below `3 GiB` free RAM (20 s cooldown instead of `2 GiB` / 60 s); `portable.rs` sets `LARP_HOST_RAM_FLOOR_MB=2048`, `LARP_INFLATE_CACHE_MB=64`, and `LARP_PIPELINE_BLOBS_MEMORY_MB=96` on `<= 20 GB` RAM systems.
- **Upgraded F9 & F10 UI (Sunset 2.0) + New `Mods` Tab:** refined 3-stop Sunset headers, `v2.0` badge, active-tab glow, selected-row accent bar, `50 ms` (20 FPS) F9 graph guide line, and a new F10 **`Mods`** tab with live free-roam `weather_override` (`Auto`, `Clear`, `Drizzle`, `Rain`, `Thunderstorm`, `Hurricane`, `Hail (Winter)`, `Sandstorm`), `rain_fix`, and loaded `runtime/mods/*.{dll,asi}` readout. *(Note: base game `1.0.2.1` includes winter cycle & hail assets, not falling XMAS snow particles.)*
- **Launcher `v2.0.0` Cache Rebuild Warning Banner:** RU/EN one-time Home banner with direct jump to Offline Precompilation and persistent `cache-version.txt` tracking.

---

# SandyPascal 2.0.0 Beta 3.1

Local validation build on PascalVice 0.9.22.

- Restored full Pascal / `meshemu` Enhanced Barrier widening in `barriers.rs` (`Read::widen(pascal_mesh)`): widens `SYNC_VERTEX_SHADING | SYNC_DRAW` to include `SYNC_COMPUTE_SHADING` on both sides of global and compute-compatible texture barriers, and widens `ACCESS_VERTEX_BUFFER` to include `ACCESS_SHADER_RESOURCE`. Eliminates compute pre-skinning / mesh-expansion races causing flickering black polygons on characters and buildings.
- Restored `v1.1.4` `mnk.rs` binding parity: `Backspace` (`0x08`) menu Back/Cancel when `B` is bound to `R`; `partner_menu_held` / `route_rb` / `route_driving` guards for `Hold E + Q` and `LB`-fire vehicle layouts; `LmbMelee = 1` in `DEFAULT_BINDINGS_INI`; `clear_bound` guard for `VK_CLEAR` (`0x0C`); removed extra `held(1)` check on `unarmed_lmb_melee`; stored clamped diagonal `m.minigame_left = [x, y]` and kept smooth WASD under `camera_locked && rs_mouse_held`.

# SandyPascal 2.0.0 Beta 3

Local validation build on PascalVice 0.9.22.

- Fixed flickering black NaN blotches on characters, buildings, and HDR dither (`940c2635dc1312f4`, `2dc364df5d3278b8`, `7c649c422f6208e4`) with `safe_norm`, `safe_pow01`, `sqrt(max(0, 1 - abs))`, and finite output guards; updated `shaders.sha256`.
- Restored smooth analog LMB/RMB workout release (`workout_since`, independent per side) and smooth minigame left-stick ramping in `mnk.rs`.
- Restored low-FPS raw camera smoothing (`LARP_MOUSE_SMOOTH_MS`, default 12 ms, exact carry conservation) in `mouselook.rs`.
- Fixed `LARP_ASYNC_COMPUTE` Custom-mode override in `portable.rs:944`.

# SandyPascal 2.0.0 Beta 2

Local validation build on PascalVice 0.9.22.

- Added a verified cache copy to a selected drive and explicit recovery through Auto.
- Added recorded draw replay to offline pipeline preparation and checked the meshemu output against dumped pairs.
- Shared the preset table between Studio and F10. Added a settings sidebar, Russian descriptions, real and displayed FPS, and a frame-time trace.
- Restored camera, radio, mouse stick controls, weather handling and optional shadow and mirror limits. Added backoff after repeated long tick holds.
- Existing settings and game saves stay in place. Hardware-specific issues still need retesting.

## Historical release notes

# SandyPascal 2.0.0 Beta — PascalVice 0.9.22 Base (VODKA 0.9.1 + meshemu v1.5.1) + Offline Shader Precompilation

Windows x64 portable update (`SandyPascal-v2.0.0-win64.zip`). Free and open-source (**GPL-3.0-or-later**, see [LICENSE](LICENSE) & [ATTRIBUTION.md](ATTRIBUTION.md)). No game files or copyrighted assets included. Built with full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`) and Sandy Bridge AVX1 compatibility (`-C target-cpu=sandybridge -C target-feature=-pclmulqdq`).

## What's new in v2.0.0 Beta

- **Major Runtime Rebase onto PascalVice v0.9.22 (`VODKA 0.9.1` + `BudgetVice 1.0.0` + `meshemu v1.5.1`):**
  - **Indexed Corner Mesh-Shader Emulation (`meshemu v1.5.1`, built without `/arch:AVX2`):** Upgraded mesh proxy with indexed corner draws (+10–12% FPS on Pascal / GTX 10xx), 64 MB scratch heap, 160 ns hook overhead, and universal `LARP_MESHEMU=0/1/auto` routing (RTX / RDNA2+ / Arc bypass the proxy automatically via System32 `d3d12.dll`).
  - **Tiled VRAM Aliasing & Smooth Pacing:** Native `LARP_ALIAS_TILED_KINDS`, `LARP_SMOOTH_PRESENTS`, `LARP_SMOOTH_COPY`, `LARP_SMOOTH_SYNC`, `LARP_COMPUTE_CONST_TABLES`, `LARP_MESH_INDEXED`, `deVIant-2` particle TDR & moonlight fixes, startup frame-heap race fix (`0x80000003`), `VGLALALA/vodka-rdna` native SEH AMD compiler guard & RDNA2/3/4 translation fixes, and 199 freshly compiled promoted replacement shaders (`cbvs`/`srvs`/`tsrvs`/`tuavs`, including Blackwell `nvidia-od` variant).
  - **Live F10 Lighting Presets (`ambient-live.txt`):** Switch between `Day / Indoor` and `Night / Contrast` live from F10 without restarting.
- **Full SandyPascal Stack Preserved & Layered Cleanly:**
  - **Native On-the-Fly Sandy Bridge / Ivy Bridge AVX1 AOT (`larp-loader/cpu_compat.rs`):** Zero offline Python `make-ivb-images.cmd` required; automatically translates main exe, title DLLs, and detour trampolines in memory on CPUs without AVX2/FMA/BMI.
  - **Native PC Audio Engine (`tequila-sound`):** Standalone Rust XMA2 / Opus / convolution reverb with runtime **AVX2+FMA / Sandy Bridge AVX1 / SSE2** dispatch, COM endpoint proxy, and Pro Audio MMCSS (completely replacing legacy console HLE audio).
  - **Surgical Rust CPU Recompilation (`larp-recomp`):** 8 pure-CPU subsystems with Sandy Bridge AVX1/SSE4.2 SIMD + `Hybrid38 rage_worker_cap` (`+0x4da4240`) + cursor-accurate pause map markers (`mapmark.rs`) + `3840x1200` ultrawide preset.
  - **Interior White Fireflies & GI Ripple Protection (`ambient.rs`, `34fb51b8a0312e82.compute.hlsl`):** Depth-aware 3×3 white firefly despiker in `ambient.rs` `raise` plus low-history bilateral GI smoothing and diffuse/specular firefly guards ported directly onto `PascalVice`'s promoted GI compute shader.
- **Built-In Offline Shader Precompilation in Launcher (`SandyPascal.exe`):**
  - Added **Tools → Offline Shader Precompilation** (RU/EN) with `Balanced (Recommended)`, `Fast`, and `Full` modes, live streaming progress output, one-click Stop/Cancel, and CLI mode (`SandyPascal.exe --prepare-shaders [balanced|fast|full]`), invoking `vodka.exe prepare-shaders --console series-s` with exact gameplay cache/device environment parity.

---

# SandyPascal 1.1.4 Beta — SysDependency LIFO Futex, Tight-VRAM Guard, Anti-Hitch PSO Bound, Exit Game, Map Markers & Dusk GI Fix

Windows x64 portable update (`SandyPascal-v1.1.4-win64.zip`). Free and open-source (**GPL-3.0-or-later**, see [LICENSE](LICENSE) & [ATTRIBUTION.md](ATTRIBUTION.md)). No game files or copyrighted assets included. Built with full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`) and Sandy Bridge AVX1 compatibility (`-C target-cpu=sandybridge -C target-feature=-pclmulqdq`). **Zero changes in `larp-shader` or `shader_cache.rs`:** existing compiled GPU pipeline caches stay intact across NVIDIA, AMD, and Intel (only 1 updated GI replacement compute shader compiles in ~0.1 s).

## Hotfix 5 (v1.1.4)

- **Restored Smooth MVFG 3×/4× Pacing (`present_queue` on Pascal) While Keeping All Hotfix 4 FPS Gains (`host.rs`):**
  - Re-enabled the dedicated `PRIORITY_NORMAL` `present_queue` on Pascal / non-DXR GPUs (`tardy` returns from `21–41/window` back to `~0/window` so MVFG 3×/4× frames flip evenly instead of bursting behind `GRAPHICS`), while preserving all three proven Hotfix 4 FPS boosts (+10% FPS & -17.5 ms p99 from uncapped 8 GB `Copies` VRAM, 6 GB-only `85%/stream6`, and `48 MiB` mip pacing).

## Hotfix 4 (v1.1.4)

- **Restored Full `v1.1.1` GPU FPS & Frame Pacing on 8 GB / Pascal GPUs (`host.rs`, `cardmem.rs`, `stream6.rs`, `mips.rs`):**
  - Disabled the dedicated D3D12 `present_queue` by default on non-DXR / Pascal GPUs (`!inline_rays`, opt-in via `LARP_DEDICATED_PRESENT_QUEUE=1`; remains ON for RTX/DXR 1.1). Eliminates per-frame cross-queue GPU context-switches on Pascal, lowers `fg_ms` back from ~45 ms to ~28–32 ms, and frees **~150–170 MiB of GDDR5 VRAM** (`FrameGen` returns from 259–282 MiB to ~113 MiB via single-slot mode).
  - Removed the artificial `512 MiB` `Pool::Copies` VRAM cap on 8 GB GPUs (kept `384 MiB` cap for `<= 6 GB` class GPUs and explicit `LARP_COPIES_CAP_MB`). Prevents ~400 MiB of active shadow buffers from spilling into System RAM over PCIe and eliminates constant 4-frame `Copies` eviction churn at `level == 0`.
  - Scoped the 85% `adaptive_tight_budget` cap and 5-tier `stream6` guard auto-activation strictly to `<= 6 GB` GPUs (`< 7 GiB`, opt-in via `LARP_VRAM_GUARD=1`), restoring the full ~7.1 GiB DXGI budget on 8 GB cards without double-squeezing VRAM.
  - Restored `PACE_BUDGET_MB = 48 MiB/frame` in `mips.rs` (eliminates the 14–18× `tex/mips/drain` CPU backlog overhead caused by the 20 MiB cap).

## Hotfix 3 (v1.1.4)

- **Replaced Legacy Console Audio HLE with Native `tequila-sound` (`runtime/crates/tequila-sound`, `larp-hle`, `run.rs`, `portable.rs`):**
  - Ported Tequila's standalone native PC audio engine (`XMA2`, `Opus`, convolution reverb, COM `ISpatialAudioClient`/`IAudioClient` endpoint proxy with auto-stereo fallback & hot-plug recovery, `Pro Audio` MMCSS scheduling with 1-decoder cap on `<=16T` CPUs, and engine audio mutex deadlock fix at `+0x5267747`).
  - Added runtime **AVX2+FMA / Sandy Bridge AVX1 / SSE2** dispatch to the convolution reverb engine so non-AVX2 CPUs (Sandy Bridge / Ivy Bridge / Xeon v2) run natively at full 8-wide SIMD speed with zero illegal instructions.
  - Removed legacy `AcpHal`/`chad`/`xapu` hardware-ring emulation (`modules/audio`, `modules/apu`, `modules/dsp`) and freed the previously reserved dedicated audio core (`LARP_AUDIO_DEDICATED_CORE=0`, `LARP_AUDIO_BUFFER_MS=150`, `LARP_PC_AUDIO_OPT=1`) back to the game's render threads.
- **Eliminated Interior White Fireflies & Surface GI Ripple (`ambient.rs`, `34fb51b8a0312e82.compute.hlsl`):**
  - Added a groupshared depth-aware 3×3 white/neutral firefly despiker directly to `ambient.rs` `Role::Resolve` (`raise`) and lowered the `limit_isolated` reflection firefly floor from `0.08` to `0.004` so dim dark-interior spikes under high auto-exposure are suppressed while real lights, bright surfaces, and foreground silhouettes stay untouched.
  - Added a depth-aware trimmed 4-neighbor spatial bilateral fill for low-history (`<= 4` frames) matte diffuse GI plus temporal diffuse/specular firefly soft-clamps inside `34fb51b8a0312e82.compute.hlsl` (0 bytes changed in `larp-shader` or `shader_cache.rs`).

## Hotfix 2 (v1.1.4)

- **Removed 60 Hz DWM `60 / 4 = 15 FPS` cap on MVFG + FSR (`host.rs`):**
  - Restored `FgNoTearing::AutoXeSS => crate::xess::loaded()` so MVFG + FSR uses `Present(0, DXGI_PRESENT_ALLOW_TEARING)` on `present_queue` without blocking on 60 Hz VBlank (keeps automatic `Present(0, 0)` for XeSS / Issue #17 and opt-in `LARP_FG_NO_TEARING=1`).

## Hotfix 1 (v1.1.4)

- **Fixed FPS drop, p99 frame spikes, MVFG tardy flips, and audio stutters observed on 8C/16T + 8 GB GPUs (`run.rs`, `hooks.rs`, `pager.rs`, `audio.rs`):**
  - Changed `LARP_PC_PROCESS_PRIORITY` (`ABOVE_NORMAL`) and `LARP_JOB_FUTEX` (`SysDependency` LIFO futex) to **opt-in** (default off) so saturated 8C/16T CPUs never starve Windows `audiodg.exe` (audio), `dwm.exe` (MVFG flips), or `thin` draw translation workers (`Hybrid38 rage_worker_cap` stays active).
  - Restored proven `budget / 3` (`~2430 MiB`) auto streaming target on `< 10 GiB` GPUs while keeping the `16 MiB` small-category protection (the `4000 MiB` cap exceeded `title_mb=3977 MiB` and disabled 8 GB streaming scaling).
  - Shortened `Xma::advance_read()` drained `try_lock` retry from `120 µs` to `15 µs` so the `TIME_CRITICAL` audio mixer thread never delays WASAPI callbacks.

## What's new in v1.1.4

- **Unified `SysDependency` User-Space LIFO Job Futex & CPU Priority (`hooks.rs`, `run.rs`):**
  - Ported Tequila `v1.0.0` cache-warm user-space LIFO `WaitOnAddress` / `WakeByAddressSingle` futex (`LARP_JOB_FUTEX=1`, `LARP_PC_FUTEX_WARM=1`, `_rdtsc()` warm-core LIFO) unified cleanly inside the `0x4DA4240` hook alongside `Hybrid38` `rage_worker_cap` (zero hook collision; preserves 4C/8T stability).
  - Added guarded `ABOVE_NORMAL_PRIORITY_CLASS` on ≥14 logical CPU systems (`LARP_PC_PROCESS_PRIORITY=0`/`normal` disables).
- **Tight-VRAM `< 10 GiB` Guard & 6–8 GB Streaming Sizing (`stream6.rs`, `cardmem.rs`, `pager.rs`):**
  - Ported 5-tier VRAM usage controller (`stream6.rs`, auto on `< 10 GiB` GPUs, `LARP_VRAM_GUARD=0` disables; from Prosecco v6.5 / Tequila `882d21a1`) and 85% adaptive VRAM budget cap in `cardmem.rs`.
  - Ported Tequila `19913c57` / VODKA 0.9.2 6–8 GB streaming target sizing (`1/2` budget on 6 GB, `3/5` capped at `4000 MiB` on 8 GB, `16 MiB` small-category protection) in `pager.rs`.
- **Anti-Hitch Bounded Graphics PSO Wait & Audio Polish (`pipeline/make.rs`, `audio.rs`, `audio/device.rs`):**
  - Bounded per-frame waits on unseen non-lasting graphics PSOs to **`8 ms`** (`LARP_PIPELINE_WAIT_MS`, default `8`; `inf` restores unbounded waits) while keeping compute/bake/cull pipelines 100% synchronous.
  - Added a bounded 120 µs retry/yield on `slot.voice.try_lock()` in `Xma::advance_read()` when drained, plus opt-in `LARP_AUDIO_FORCE_WASAPI=1` for plain WASAPI endpoint fallback testing.
- **Pause Menu Exit Game, Cursor-Accurate Map Markers, `3840x1200` & Dusk GI Fix (`exit_game.rs`, `mapmark.rs`, `settings.rs`, `34fb51b8a0312e82.compute.hlsl`):**
  - Ported native pause-menu **Exit Game** row (`LARP_EXIT_GAME=0` disables; LMB v0.9.1 / Tequila `b7e7e972`).
  - Ported cursor-accurate pause map markers (`mapmark.rs`; VK v0.9.2 / Tequila `e4886623`).
  - Added **`3840x1200`** (32:10) ultrawide preset (`daab60cc`) in F10 and launcher auto-detection.
  - Ported dusk far trees & water temporal GI flicker fix + NaN/Inf radiance guards (`87203799`) into Classic `34fb51b8a0312e82.compute.hlsl`.

---

## Included from v1.1.3 Beta — Zero-Underrun Audio, Async Submit-Release, Stall Fixes & Universal GPU Labels

Windows x64 portable update (`SandyPascal-v1.1.3-win64.zip`). Free and open-source (**GPL-3.0-or-later**, see [LICENSE](LICENSE) & [ATTRIBUTION.md](ATTRIBUTION.md)). No game files or copyrighted assets included. Built with full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`) and Sandy Bridge AVX1 compatibility (`-C target-cpu=sandybridge -C target-feature=-pclmulqdq`). **Zero changes in `larp-shader` or `shader_cache.rs`:** existing compiled GPU pipeline caches stay 100% intact across NVIDIA, AMD, and Intel (0% re-translation, 0% recompile).

## What's new in v1.1.3

- **Zero-Underrun Audio Pipeline (`audio/device.rs`, `audio.rs`, `placement.rs`):**
  - Raised default `LARP_AUDIO_DEVICE_MS` from `80` to `100 ms`, added dynamic `IMMDevice::Activate` hooking plus `IAudioClient` / `IAudioClient2` / `IAudioClient3`, and verified live on Windows 11 with `xaudio2_9.dll` (`XAudio2Create` + `CreateMasteringVoice` → `asked_ms=100, refused=false`).
  - Kept the dedicated audio physical core strictly exclusive to `TIME_CRITICAL` title audio mixer threads (routing all 4 `HIGHEST`-priority XMA workers to `worker_mask`), added pre-decode on `Xma::enable()`, and added a lock-order-safe inline emergency decode in `Xma::advance_read()` when a ring drains empty with valid input.
- **Async `larp-submit-release`, Zero-Stall `dlssfg` Transitions & Inline Small Closes (`queue.rs`, `dlssfg.rs`, `shadow.rs`):**
  - Added dedicated `larp-submit-release` worker (`LARP_SUBMIT_RELEASE_ASYNC=1`, default on) to offload `release_held` (~4.4 ms/frame) from `larp-submit-ahead` while preserving strict FIFO order (`Queue::held` + `RELEASING`), and fixed a missing `WAITING_LEN` update in `wait_now()`.
  - Eliminated 191–595 ms `dlssfg_ms` stalls in `dlssfg::present`'s `aside()` fallback by dropping stale queued/staged frames and using zero-CPU GPU fence ordering instead of synchronous `Present` + 2-second CPU `p.wait()`.
  - Inlined buffer closes `<= 64 KiB` under `OWNED_SENDS` (~1–3 µs) so preempted title threads cannot stall `larp-submit-ahead` for 10+ ms inside `OWNED_WRITERS.wait()`.
- **Stricter 8 GB VRAM `Copies` Cap & Universal GPU Labels (`shadow.rs`, `submitzones.rs`, `menu.rs`):**
  - Enforced `cardmem::may_place()` in `Shadow::uploaded_copy()` so excess buffer-object copies spill cleanly to `L0` shared memory instead of exceeding the `384/512 MiB` VRAM cap.
  - Replaced hardcoded `GTX1070Ti async` log tag and `Xeon + 1070 Ti` F10 preset label with neutral `gpu_frame (async)` and `Balanced (8 GB)` / `Сбаланс. (8 ГБ)` (preserving the `sandypascal_pc` INI key).

---

## Included from v1.1.2 Beta (Hotfix 8)

Windows x64 portable update (`SandyPascal-v1.1.2-win64.zip`). Free and open-source (**GPL-3.0-or-later**, see [LICENSE](LICENSE) & [ATTRIBUTION.md](ATTRIBUTION.md)). No game files or copyrighted assets included. Built with full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`) and Sandy Bridge AVX1 compatibility (`-C target-cpu=sandybridge -C target-feature=-pclmulqdq`). Compiled GPU pipeline blobs (`cache/pipelines/blobs/`) stay 100% compatible on NVIDIA & Intel; AMD Radeon re-translates once with RDNA guardrails.

## What's new in v1.1.2 Hotfix 8

- **Out-of-Process AMD Compute PSO Compiler Pool (`pipeline/amd_worker.rs`, `pipeline/host.rs`, `pipeline/make.rs`, `apps/larp/src/main.rs`):**
  - Replaced the HF6 in-process `Sleep(INFINITE)` VEH thread park (which leaked `amdxc64.dll`'s internal driver lock and caused 1% CPU hangs on driver `32.0.21045.35002`) with a crash-isolated child compiler pool (`sp-amd-compile-worker`, active only on AMD, `LARP_AMD_OUT_OF_PROCESS=0` disables).
  - Uncached AMD compute PSOs compile in a silent worker child (`SEM_NOGPFAULTERRORBOX`), return `GetCachedBlob()` over a pipe, and materialize via `D3D12_CACHED_PIPELINE_STATE`. If `amdxc64.dll` throws `0xc0000005`, only the child exits — freeing 100% of driver locks immediately, recording the bad key to `warm-bad.txt`, and respawning a clean child with zero hangs.
  - Replaced the in-process VEH handler with a lock-free fail-fast Win32 `WriteFile` + `FlushFileBuffers` recorder (returns `EXCEPTION_CONTINUE_SEARCH`, never deadlocks).
- **AMD RDNA Shader Guardrails (`larp-shader`: `amd_branches.rs`, `emit/mod.rs`, `emit/lower.rs`, `shader_cache.rs`):**
  - Ported `branch_on_plain_conditions` (`LARP_AMD_BRANCHES`, default on for AMD) and `fold_ped_search` (scoped to `dd24ff46af3ae6ee` on AMD) plus safe AMD float opts (`FAST_FP | FAST_MUL_LEGACY` disabled by default on AMD; `LARP_AMD_FAST_FP=1` opts back in) from `kazin1898/Larp-Navi` (GPL-3.0-or-later). Strictly gated to `host_amd()` — zero DXIL changes on NVIDIA/Intel.
- **GPU-Aware `present_queue` Policy (`host.rs`):**
  - Disabled the dedicated second `DIRECT` `present_queue` by default on AMD (`LARP_DEDICATED_PRESENT_QUEUE=1` opts in) to prevent RDNA 1/2 first-frame cross-queue `0x887A0006` TDRs while keeping MVFG tear-free (`Present(0, 0)`).
  - Lowered `present_queue` priority from `HIGH` to `NORMAL` on non-DXR / Pascal GPUs so MVFG stays decoupled (`drops = 0, tardy = 0`) without mid-draw GPU preemption stalls against `GRAPHICS` (DXR 1.1 Turing/RTX/Arc keep `HIGH`).
- **Proactive VRAM `Copies` Ceiling on ≤ 8 GB GPUs (`hostmem.rs`, `cardmem.rs`, `memory.rs`):**
  - Capped `Pool::Copies` VRAM residency at `384 MiB` (6 GB class) / `512 MiB` (8 GB class, `< 10 GiB` budget; `LARP_COPIES_CAP_MB` overrides) and enabled early idle copy trimming before `pressure_level` reaches `1`, preventing `1+ GiB` `Copies` bloat from colliding with `AliasPool` bursts (`level = 2` / `no_room > 0`).
- **Unlocked F10 Upscaler in Launcher (`launcher/app/src/portable.rs`):**
  - Stopped setting `LARP_UPSCALER` and `LARP_UPSCALER_SCALE` env vars on fresh installs (which locked F10's Upscaler & Upscaler Mode rows). Now seeds `upscaler_mode` into `settings.ini` only when missing and leaves `upscaler` unlocked (auto-selecting DLSS on RTX or FSR elsewhere).

## Included from v1.1.2 Hotfix 6–7

- Restored full whole-program **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`), recovering full CPU draw/bind speed (`thin_draw_ms` -40%, `bind_tables_us` -43%).
- Lowered default mip pacing to `20 MiB/frame` (`mips.rs`), raised `LARP_XMA_HOLD_MS` to `900 ms`, kept `PICTURES_RING = 3` (`drops = 0, tardy = 0`), and fixed 8 GB `PrettyLow` preset (`menu.rs`).
- Enabled portable 1M view heap (`descriptor/host.rs`) and auto-skipped NVIDIA `191ecaed` shadow replacement & RDNA 3/4 breakable-glass prepass (`cad3ecfdcdcf2a7d`) on AMD.

## Included from v1.1.2 Hotfix 5

- **Fixed MVFG / FSR Frame Generation Bunching on GPU-Bound Cards (`host.rs`, `dlssfg.rs`):**
  - **Root cause fixed:** Previously, both the title's 50+ ms 3D frame render and `dlssfg`'s generated frame flips (`Gen(0)`, `Gen(1)`, `Kept`) shared the exact same D3D12 `GRAPHICS` queue and fired on a CPU submit timer before the frame even finished on GPU — causing all 2–4 `Present(0, ALLOW_TEARING)` flips to queue behind the 50 ms render and burst out within ~0.4 ms so a 60 Hz monitor only scanned out 1 frame while the FPS counter reported 3× (`tardy = 51–117/5s`).
  - **Dedicated High-Priority `PRESENT_QUEUE`:** Created a separate `D3D12_COMMAND_LIST_TYPE_DIRECT` queue with `D3D12_COMMAND_QUEUE_PRIORITY_HIGH` (`LARP_DEDICATED_PRESENT_QUEUE=0` disables; automatically bypassed for Streamline DLSS-G, Intel XeSS FG, and `LARP_ONE_QUEUE=1` legacy/Arc profiles) and bound the DXGI swap chain to it with tear-free `Present(0, 0)` when FG is active.
  - **GPU-Fence-Anchored Pacer + 3-Slot `Pictures` Ring:** `dlssfg::pacer()` now sleeps with zero CPU overhead on `ID3D12Fence::SetEventOnCompletion` until the frame's MVFG/FSR generation actually finishes on `GRAPHICS`, measures true GPU-to-GPU frame cadence, and paces `Gen(0)`, `Gen(1)`, …, `Kept` evenly on `PRESENT_QUEUE` out of a 3-slot `COMMON`-state `Pictures` ring while `GRAPHICS` renders the next title frame in parallel.

## Included from v1.1.2 Hotfix 4

- **Fixed `v1.1.2` FPS Drop & `10–11 ms` Sparse Tile Stutters (`sparse.rs`):**
  - Fixed a `v1.1.2` regression where coalescing `NULL` tile unmaps with physical heap `MAP`s in one `ops` list forced `no_hazard = false` and `has_unmaps = true` on **every** streaming map in the same frame — stripping `D3D12_TILE_MAPPING_FLAG_NO_HAZARD` on NVIDIA/AMD GPUs and causing `700–893 ms` per-window `tile_sig_us` stalls and `10–11 ms/frame` `tiles` spikes.
  - When `LARP_SPARSE_NO_HAZARD=1` (NVIDIA/AMD default), `unmaps` and `maps` now dispatch separately so **100% of streaming `MAP` batches retain `D3D12_TILE_MAPPING_FLAG_NO_HAZARD`** (while retaining dead-buffer expansion off the registry lock, reused scratch vectors, and mixed NULL+heap batching on Arc/legacy GPUs where `NO_HAZARD=0`).
- **Fixed Startup `shadow_rendering` Preset Override (`settings.rs`):**
  - Explicit `shadow_rendering` values in `settings.ini` (`close` / `near` / `off` / `all`) now call `shadow_rendering::set_live()` immediately at startup instead of waiting for a manual F10 preset toggle to override `LARP_SKIP_SHADOW_MESH`.

## Included from v1.1.2 Hotfix 3

- **Fixed Black Screen on Pascal GPUs (`portable.rs`):**
  - Permanently restored `LARP_SKIP_UNBUILT_RT=0`, `LARP_SKIP_RT_SHADOW_PREP=0`, and `LARP_SKIP_DEAD_RT=0` by default on all GPUs so non-DXR RT compute passes are never skipped automatically (preventing blank 3D scenes on Pascal).
- **Fixed Fast-Driving Stutters & GPU Frame Slowdowns (`host.rs`, `portable.rs`):**
  - Reverted `LARP_PRELUDE_UPLOADS` from `medium` (`2048 KiB`) back to `small` (`256 KiB`) while keeping the zero-cost `last_dst_raw` barrier dedup fast-path. Stops 500–700 KiB streaming heap/tile bursts from folding synchronously onto the graphics prelude list (`prep_ms` spikes `66–75 ms` and `small` spikes `19–20 ms` eliminated).
- **Fixed Model Flickering & Descriptor Cache Churn (`draw.rs`, `run.rs`, `portable.rs`):**
  - Restored `LARP_RECOMP_TUPDATE_OPT` and `LARP_ANIM_LPT_PRIO` to opt-in (`0` by default, matching upstream) so pre-render entity bucket and animation scheduler patches cannot trigger periodic model flickering.
  - Restored `TransientTableCache` to `128` sets and `32` probes / `20%` cold-bypass threshold (keeping the fast AVX1 first-record reject), eliminating cold-layout deep-copy churn that slowed `thin_draw_ms`.
- **Retained Every Proven Win from Hotfix 1 & Hotfix 2:**
  - Native **Sandy Bridge AVX1 / SSE2** SIMD kernels in `larp-recomp` (`core_rt.rs`, `alloc.rs`), bounded 2-window GPU profiler (`LARP_GPU_PASS_PROFILE=1`), live F10 preset shadow keys (`menu.rs`), parallel **ThinLTO** (`codegen-units = 16`) fast release builds, `xma_busy = 0` (`RwLock` + epoch fix), jitter-aware `MVFG` floor (`late = 0` / `drops = 0` steady), and all vehicle `[X]` / Numpad flight control fixes.

## Included from v1.1.2 Hotfix 1

- **Vehicle `(X)` Xbox Prompt & Lockout Fix (`mnk.rs`, `stock-controls.txt`):**
  - Fixed HUD prompts falling back to circular Xbox `(X)` icons (and blocking vehicle `X` actions like drop/stow/drive-by weapon switch) when `Handbrake = Space` claimed the sole `Space` binding on `X`. Stock defaults and clean bindings now keep `X = Space, X` (displaying crisp PC `[X]` key caps in vehicles while `Space` stays Handbrake and `SwitchShoulder = X` only activates while aiming on foot) and exclude `VehicleRadio` (`Q`) from `driving_fire_keys`.
- **Full Classic PC Numpad Aircraft Controls (`mnk.rs`, `stock-controls.txt`, `launcher`):**
  - Added dedicated **`AircraftRollLeft` (`Num4`)** and **`AircraftRollRight` (`Num6`)** alongside `A`/`D`, and updated default aircraft pitch to **`AircraftPitchForward = Num8, Shift`** and **`AircraftPitchBack = Num5, Ctrl`** (so full-size desktop keyboards fly natively with `Num8/Num5/Num4/Num6` + `W/S` throttle + `Q/E` yaw + `G` landing gear while TKL/laptop keyboards keep `Shift/Ctrl` out of the box).
  - Added automatic **`VK_CLEAR` (`0x0C`)** fallback for `Num5` so pulling the nose up to take off still works even if `NumLock` is toggled off.
- **Input & Launcher Controls Bug Fixes (`mnk.rs`, `launcher/app/src/ini.rs`, `launcher/ui/{app.js,en.json}`):**
  - **Mouse Wheel Reversal & Hitch-Gap Fix:** Reversing wheel scroll direction now clears opposite-direction queued notches immediately, and `Wheel::poll` measures the release gap from the actual release poll so frame hitches never collapse the gap between clicks.
  - **Startup Fault Tolerance:** A single invalid line in `bindings.ini` (such as a typo or invalid value) is now skipped with a warning at startup instead of disabling mouse & keyboard for the entire session.
  - **Single-Key Rebind Preserves `AutoPadLayout`:** Rebinding one key in `F10 -> Controls` on a file without an explicit `AutoPadLayout` line now preserves `AutoPadLayout = 1` instead of silently disabling automatic layout routing.
  - **Launcher Controls UI Fixes:** Removed the invalid `toggle` option from `SprintMode` (now strictly `holda` / `tap` / `click` / `hold`), added missing `auto` to `Prompts`, and exposed `AircraftRollLeft`, `AircraftRollRight`, and `CameraNext`.
- **Windows 11 `IAudioClient3` WASAPI Buffer Floor Fix (`audio/device.rs`) & True `xma_busy` Fix (`audio.rs`):**
  - Hooked **`IAudioClient3::InitializeSharedAudioStream` (vtable slot 20)** in addition to `IAudioClient::Initialize` (slot 3): on Windows 10/11, `xaudio2_9.dll` opens shared-mode streams through `IAudioClient3`, which bypassed the slot-3-only hook. Shared streams now reliably redirect to the configured `LARP_AUDIO_DEVICE_MS` (`80 ms`) buffer floor with automatic fallback if refused.
  - Changed `Block::inputs` to `RwLock`, stopped `Input::pin` from churning global `HEAP_EPOCH` on every XMA frame (~1000×/s, now bumped only on `heap_free`), and split `Taken::refill` results into `Wrote`/`NoSpace`/`Busy` so already-full rings are never miscounted as `xma_busy`.
- **Jitter-Aware `MVFG` Pacer Floor (`dlssfg.rs`):**
  - Added a 25th-percentile `recent_floor` over the last 5 frame intervals so `Kept` lands cleanly before natural `-15%` fast frames (`53↔73 ms` oscillation), slashing `MVFG LATE` drops without collapsing cadence on single outliers.

## Included from v1.1.2

- **Zero-CPU WASAPI Audio Buffer Floor & Lock-Free XMA Audio (`audio/device.rs`, `audio.rs`, `xma.rs`, `xmem.rs`):**
  - **Shared-Mode `IAudioClient::Initialize` Buffer Floor (`LARP_AUDIO_DEVICE_MS=80` default, `0..=200 ms`, configurable in Engine & Audio):** Raises short console-sized Windows WASAPI endpoint buffers to `80 ms` at **0% extra CPU cost** (with automatic fallback if a driver refuses), preventing hardware endpoint underruns/crackles during 65–100 ms frame hitches or Windows paging (adapted from `recompdev/tequila` `f80a5b42`, GPL-3.0-or-later).
  - **Resident APU Audio Memory (`LARP_AUDIO_LOCK=1`, 256 MiB cap) + Lock-Free XMA Ring Cache:** Keeps active XMA input/output rings in the Windows working set (`VirtualLock`) so 16 GB RAM pressure never pages out audio buffers, adds an epoch-validated `Arc<Block>` ring pointer cache in `Taken::refill` (`xma_busy → 0`), switches single-bit context flags to single-op atomic `fetch_and`/`fetch_or`, adds word-wide `trailing_ones()` scanning in `xmem.rs`, and vectorizes XMA IMDCT late butterflies with **bit-exact native 4-wide AVX1 `f64`** SIMD.
- **Eliminated 150–434 ms Low-RAM Freezes, 45 ms Tile Spikes & MVFG `LATE` Drops (`heaps.rs`, `sparse.rs`, `residency.rs`, `pieces.rs`, `pipeline/make.rs`, `dlssfg.rs`):**
  - **Zero On-Frame Heap Destruction (`heaps.rs`, adapted from VODKA v0.9.1 / Tequila `2fa71e6d`):** Dedicated `larp-heap-release` background reaper (`sync_channel(8)`) with non-blocking `defer_heap` under low RAM so 128 MiB D3D12 upload/readback heaps are never synchronously destroyed on the frame/submit thread.
  - **Batched Mixed `UpdateTileMappings` & Faster Idle Drain (`sparse.rs`, `residency.rs`, `pieces.rs`, adapted from Tequila `e90cf957` & `b590b182`):** Coalesces NULL unmaps with the resource's first backing heap in a single `UpdateTileMappings` call, moves dead-buffer expansion and telemetry off the registry lock, drains idle tiles faster (`1 s`) at pressure level 2, adds a 256-bucket lock-free `PendingKeys` negative-membership filter to `residency::settle()`, and adds O(1) `FreeUnits` upper-bound skipping in `pieces.rs`.
  - **16 GB RAM PSO Worker Floor (`pipeline/make.rs`):** Keeps `>= 2` pipeline compile workers active whenever virtual commit headroom is `>= 4 GiB` even during transient Windows physical standby-cache dips (`avail_phys_mb < 256`), preventing 500+ ms single-worker `pso_wait_ms` stalls.
  - **Smoother `MVFG` Frame-Generation Pacer (`dlssfg.rs`):** Paces against a `92%` interval budget with `4 ms` deadline headroom so early real frames (`-8%..-12%` jitter) no longer preempt `Kept` and trigger `LATE` catch-up drops.
- **Visible Falling Rain & Dynamic Weather Overhaul (`rain.rs`, `weather.rs`, `hooks.rs`):**
  - Ported Tequila / `larp-more-better` `rain.rs` (`PRECIPITATION_TAGS` intensity floor `0.2–1.0` in `RAIN_FX_OVERRIDE` so falling rain is clearly visible in the air instead of `5.5e-5` intensity) and `weather.rs` (`weather_mutex = 0xAB4_5E60`, stuck-weather watchdog, smooth 2-minute transitions, `LARP_WEATHER_FIX` default ON).
- **Smart Startup Shader Precompilation (`portable.rs`, `main.rs`, `ui`):**
  - Fixed unexpected mid-gameplay pipeline compilation on native hardware-mesh NVIDIA RTX GPUs with 16 GB RAM (e.g., Ivy Bridge + RTX 5050): Auto mode now keeps `LARP_LAZY_PIPELINES=0` (full startup precompilation into the driver cache) with lean `LARP_PRELOAD_NO_DEPTH=drawn` RAM usage on native RTX `>= 8 GB VRAM`, while keeping fast lazy startup on Pascal/AMD/Intel/Legacy/`<= 6 GB` GPUs.
  - Added a **Startup Shader Precompilation** (`auto` / `full` / `lazy`) control in **Engine & Audio** so any user can opt into full startup precompilation or fast lazy startup.
- **Full GPL-3.0 & Repository Hygiene:** Added root `LICENSE` (GNU GPL v3.0) and `ATTRIBUTION.md`, removed legacy screenshots and hardcoded local paths from packaging scripts, and aligned launcher metadata and documentation to neutral open-source compatibility framing.

---

# SandyPascal 1.1.1 Beta (Hotfix 3) — Zero-Stutter Audio Overhaul, Surgical Rust Recompilation (`larp-recomp` + Native AVX1/SSE4.2 SIMD) & 48 MiB/Frame Mip Upload Pacing

Windows x64 portable update (`SandyPascal-v1.1.1-win64.zip`). No game files. Keeps **100% compatibility** with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## What's new in v1.1.1 Hotfix 3

- **Zero-Stutter Audio Overhaul (`placement.rs`, `audio.rs`):**
  - **Hybrid Dedicated + Unpinned XMA Scheduling (`DSP late = 0`, minimal `xma_drained`):** Places half of the `XMA` workers (`priority=HIGHEST=2`, strictly below `TIME_CRITICAL=15`) on the dedicated physical audio core (`0xc000`, zero render/thin contention) and leaves the remaining `XMA` workers unpinned across all fast/available cores instead of trapping them on saturated worker cores, keeping `MMCSS` strictly opt-in (`LARP_AUDIO_MIXER_MMCSS=1`) so Windows `SystemResponsiveness` throttling never triggers `DSP late` or `Hybrid19` throttling.
  - **6-Block Pass-1 Rescue + Preemptible 3 ms Pass-2 Decode-Ahead:** Empty/urgent voices immediately receive up to `6` decoded blocks (`16 ms` PCM = 3 full audio quanta) in Pass 1, while Pass 2 maintains a full `3000 µs` speculative decode-ahead budget with per-partition `partition_urgent` preemption on `rounds >= 2` (`< 0.1 ms` rescue turnaround).
- **RTSS / Overlay-Proof Launcher (`main.rs`):**
  - Fixed intermittent black/white blank launcher windows caused by `RTSSHooks64.dll` (MSI Afterburner / RivaTuner) crashing the WebView2 GPU process (`0xc0000005`), synchronous startup `sp-probe.exe` blocking `event_loop`, and Win32 white background brush flashes — switched launcher WebView2 to software compositing (`--disable-gpu --disable-gpu-compositing`, freeing ~80–120 MiB VRAM for the game), moved `platform`/`run_check` off the UI thread, applied a dark `#100c20` Win32 HWND brush, and added explicit WebView2 bounds/compositor wakeup on window reveal.
- **Surgical Rust Recompilation (`crates/larp-recomp`, adapted from `recompdev/tequila` & `larp-more-better`, GPL-3.0-or-later):**
  - Replaces **58 hot pure-CPU title functions** (`sync`, `lookup`, `alloc`, `lod`, `spatial`, `core_rt`, `jobs`, `stream_gc`) with native compiled Rust (`LARP_RECOMP=1` active by default, `LARP_RECOMP=0` disables; D3D12/render hooks remain strictly opt-in via `LARP_RECOMP=2` to avoid `DXGI_ERROR_DEVICE_HUNG`).
  - **Native Sandy Bridge AVX1 / SSE4.2 SIMD Fast Paths:** Added native 8-wide **AVX1** (`spatial_radius_cull_avx1` for `#18` hottest function `vic_SpatialRadiusCullAvx2`, plus AVX1 `clear_slots`) and native 128-bit **SSE4.2** (`lookup_shader_param_sse42`, `open_hash_probe_sse42`) alongside runtime AVX2/AVX-512 dispatch for modern CPUs — eliminating AOT emulation overhead on those hot kernels entirely.
  - Installed after title hooks/TLS setup and before `prepare_cpu_compat()` (`sandy_prepare`), with all **78/78** prologues bit-for-bit verified against `game_scarlett_master.exe`.
- **48 MiB/Frame Mip Upload Pacing (`mips.rs`, `texevents.rs`, `detile_gpu.rs`, ported from `recompdev/tequila` `a58164b5`, GPL-3.0-or-later):**
  - Paces optional streamed mip-texture upgrades across frames with a `48 MiB/frame` upload budget (`LARP_MIPS_FRAME_BUDGET_MB=48`, `0` = off) using Union-Find whole-texture/handle grouping so fast-driving texture bursts no longer dump 150+ MiB of BC7 copies into a single graphics submission, while first-ever and loaded textures (`must = true`) always go immediately with zero pop-in stalls.

## Included from v1.1.1 Hotfix 2 (Deep CPU Optimization)

- **Sandy Bridge / Ivy Bridge AOT Compiler Overhaul (`isa_jit_patch.h`, `sandy_bridge.cpp`):**
  - **Exact Intra-Block Dead-YMM Register Analysis (`SANDY_DEAD_REG_OPT=1`):** Proves which `YMM0..15` registers are unconditionally overwritten before any read in the same basic block and uses them as zero-spill scratch registers — eliminating 32/64-byte stack frames (`lea rsp`, unaligned `vmovdqu` store/load + Sandy Bridge store-forwarding stalls) across `vfmadd231*`, aliased `132`/`213` FMA3, 256-bit AVX2 ops (`vpadd*`, `vpmul*`, `vpshuf*`, shifts, `vpmovmskb`), and coalesced `fma_run` blocks!
  - **Exact Intra-Block Dead-EFLAGS Analysis:** Eliminates ~20-cycle serializing `pushfq`/`popfq` pairs on `rorx`, `shlx`, `shrx`, `sarx`, `mulx`, 16-bit `movbe`, and `vpmovmskb` whenever arithmetic flags are unconditionally overwritten before any read (`cmp`/`test`/`add`/`sub`/`and`/`or`/`xor`/`neg`/`ucomis*`).
  - **Expanded `fma_run` Coalescing + Single-Scratch AVX2:** Widens `fma_run` bridge window (`4 -> 6`), allows pure non-RSP GPR instructions and zero-spill RSP-relative FMA3 loads inside coalesced runs, and skips spilling unused `t1` on register-only AVX2 shifts/broadcasts/shuffles/extends.
  - Verified with live-execution machine-code unit tests (`sandy_aot_selftest`) on real AVX1 hardware.
- **Unthrottled Thin GPU Translation Workers (`portable.rs`):** Switched `SP_H19` from `adaptive` to `audio` when `LARP_AUDIO_DEDICATED_CORE=1` is active (6+ core / 8+ thread CPUs), stopping `scheduler19` from throttling 2 of the 7 `larp-list` workers (`reduction=2`) while audio is clean (`DSP late = 0`), while preserving instant emergency back-off on real audio pressure.
- **Hot-Path `larp-gpu` CPU & Cache-Line Optimization (`hybrid16.rs`, `draw.rs`, `renderopt.rs`):**
  - Replaced ~650,000/s contended cross-core `LOCK XADD` telemetry increments across all 7 Thin workers with thread-local 256-batching and 64-byte cache-line padding between audio (`DSP`, `XMA_*`) and GPU counters.
  - Vectorized `records_eq_nonzero` with native Sandy Bridge **AVX1** (`vmovupd` + `vxorpd` + `2× vptest`, zero AVX2 instructions), upgraded `TransientTableCache::hash` to 2-way ILP multiply-mix, enabled `LARP_OPT_VIEW_MIRROR=1` by default (skipping redundant WC PCIe stride writes and `AtomicSlotSet` updates), and reused `Built::owing` buffers in place.
- **Whole-Program Fat LTO (`Build.ps1`):** Compiled `vodka.exe` with `lto = "fat"` and `codegen-units = 1` (still 100% universal `-C target-cpu=sandybridge -C target-feature=-pclmulqdq`).

## Included from v1.1.1 & Hotfix 1

- **GPU optimization in MVFG (`mvfg.rs`):** Batched all 6 history-copy transitions (`picture`, `depth`, `vectors`) into 2 `ResourceBarrier` calls instead of 6 separate pipeline flushes (eliminating 4 L2/compute drains per frame on Pascal/GTX 10) and removed the redundant trailing global `UAV(None)` barrier after `RESOLVE`.
- **Smooth MVFG pacing without 60 Hz DWM judder (`host.rs`, `portable.rs`):** Changed `LARP_FG_NO_TEARING` to `auto` by default — automatically enables tear-free `Present(0, 0)` when Intel XeSS is active (preserving the Issue #17 fix), while keeping low-jitter `ALLOW_TEARING` pacing on MVFG + FSR (`MVFG tardy = 0.54%`).
- **Zero driving stutter / RAM bloat (`draw.rs`, `cardmem.rs`):** Kept compact per-thread `TransientTableCache` bounds (`~6.4 GB` vs `8.9 GB` RAM on 16 GB PCs) and set the `cardmem.rs` mip-retrim guard to a true emergency `< 256 MiB` every `900` frames so normal driving never triggers periodic texture eviction/re-stream stutters.
- **Zero-stutter audio polish (`audio.rs`, `dsp.rs`, `placement.rs`):** Pre-initialized `fft::fft_plan()` on DSP worker startup (`0` DSP late), upgraded XMA Pass-1 rescue to up to 4 blocks (`10.6 ms` PCM) with a `3 ms` Pass-2 budget, and placed half of the XMA workers on the dedicated physical audio core (`priority=2` strictly below `TIME_CRITICAL` DSP/mixer).
- **Fixed missing character/body shadows & floating tree trunks (Issue #16) (`portable.rs`, `menu.rs`, `settings.rs`):** Stopped toggling `meshemu/skip-shadows.txt` on startup (always kept `.off` so live F10 `shadow_rendering` switches never lose character body shadows), removed jittery `temporal` shadows from F10, clamped `small_cull_threshold <= 4.0` and `lod_scale >= 0.25` across all presets and `draw_scale`, and removed 5 heavy `AliasPool`-recreating keys from live preset switches.

---

# SandyPascal 1.1.0 Beta — Zero-Freeze Pacing, Tear-Free MVFG/XeSS, Bulletproof Audio, Ultrawide 3440×1440 Fix & Isolated Legacy D3D12/Wave64 Profile

Windows x64 portable update (`SandyPascal-v1.1.0-win64.zip`). No game files. Keeps **100% compatibility** with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## What's new in v1.1.0

- **Zero periodic 735–948 ms hitches & smoother frame pacing (`bridge.cpp`, `dlssfg.rs`, `host.rs`, `heapfeed.rs`, `submitahead.rs`, `cardmem.rs`):**
  - Disabled blocking `SandyTelemetry.asi` `vhapi::flowRun` world scans by default (`SP_TELEMETRY_FLOW=1` opt-in), eliminating 65+ periodic `735–948 ms` micro-freezes every 5 minutes.
  - Fixed the MVFG `pacer()` scheduling jitter (`tardy` back down to `<0.5%`), upgraded the non-Streamline swap chain to **triple buffering** (`LARP_SWAP_BUFFERS=3`), enabled non-blocking **tear-free FG presentation** (`LARP_FG_NO_TEARING=1`, fixing **Issue #17** `MVFG + XeSS` screen tearing), lowered `heapfeed` `park_at` from `320` to `48` (cutting `12–40 ms` `WriterMax` stalls), lowered `larp-submit-ahead` priority below audio (`ABOVE_NORMAL`), and added proactive `16 GB` RAM retrim (`cardmem.rs` when `pc_ram_free_mb < 1536`) to prevent 1.5–2 s Windows pagefile stalls.
- **Bulletproof zero-stutter audio (`audio.rs`, `portable.rs`, `main.rs`):**
  - Strict thread-priority hierarchy (`DSP TIME_CRITICAL (15)` > `XMA / APU / Pacer HIGHEST (2)` > `SubmitAhead ABOVE_NORMAL (1)` > `Title NORMAL (0)` via `LARP_TITLE_PRIORITY_MAX=0` on `<=16T` CPUs).
  - Raised default audio ring/hold buffers to `600 ms / 750 ms` (`LARP_AUDIO_BUFFER_MS=600`, `LARP_XMA_HOLD_MS=750`), raised proactive XMA refill wake threshold from `50%` to `60%`, and switched active decoder loops to `yield_now()` while voices still need PCM so `XMA drained` stays near zero alongside `DSP late ≈ 0`.
- **Fixed Ultrawide `3440×1440` checkerboard/pixelated image (`mods.rs`, `dlss.rs`, `portable.rs`):**
  - Launcher and `mods::unlisted_resolution()` now stay synced with `settings.ini` so `larp-ultrawide` always activates for `3440×1440`, `2560×1080`, `2560×1600`, `1920×1200`, `1680×1050`, and `1280×800`.
  - `dlss::scaled_size()` now aligns wide non-32-divisible widths (`3440`, where `3440 / 16 = 215` is odd) to `32 px` so half-resolution internal buffers stay `16 px` tile-aligned with zero checkerboard artifacts.
- **Isolated capability-driven Legacy D3D12 / Wave64 GPU profile (`barriers.rs`, `host.rs`, `resource.rs`, `mesh_batch.rs`, `probe.cpp`, `portable.rs`, `ui`):**
  - Added a completely isolated Legacy D3D12 resource-barrier & resource-creation fallback (`LARP_LEGACY_BARRIERS=1`, `0` on all modern GPUs — zero overhead and zero behavior change for NVIDIA GTX 10xx+/RTX, AMD RDNA 1+, and Intel Arc).
  - Exposed **`Legacy (Wave64 / Old D3D12)`** in the launcher's Mesh/GPU selector and auto-fallback for D3D12 Feature Level 12_0 GPUs lacking Enhanced Barriers or Wave32 (e.g., AMD Radeon RX 580/570 Polaris on Windows Adrenalin), with zero GPU model hardcoding.
- **DirectStorage cache recovery tool (`portable.rs`, `main.rs`, `ui`):**
  - Added a **«Clear DirectStorage Cache» / «Сбросить кэш DirectStorage»** button in **Tools / Инструменты** that deletes only `cache/dstorage` without touching compiled shaders, PSOs, `meshemu`, or saves — directly resolving stuck hunter loading loops.
- **Full Pascal MeshEmu env parity in GUI launcher (`portable.rs`):**
  - Added `LARP_MESH_STAGE_MASK=1`, `LARP_MESH_COMPACT_ZERO=1`, `LARP_MESH_ARENAS=2`, `LARP_MESH_UNIFIED_BATCH=1`, `LARP_MESH_TRIVIAL_FAST=1` whenever `meshemu` is active.

---

# SandyPascal 1.0.9 Beta — Studio Sunset UI/F10, Double-MeshEmu Fix, Clean Low-Latency Audio & Smart Saves

Windows x64 portable update (`SandyPascal-v1.0.9-win64.zip`). No game files. Keeps full compatibility with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## What's new in v1.0.9

- **Fixed GUI launcher double mesh-emulation bug (`host.rs`):** When launching from the GUI launcher (`SP_MESH=emulated` + `meshemu`), `host.mesh_shaders()` previously forced `false` even when `meshemu`'s `d3d12.dll` proxy was loaded, sending every mesh draw through the slow software `draw::pascal` / `mesh_batch mode=prefix` fallback (+287 MB `Bind` RAM/VRAM, +46 ms CPU flush overhead, half FPS). Fixed so loaded `meshemu` always uses fast single-step `DispatchMesh` corner shaders, while cleanly falling back to `draw::pascal` only when `meshemu` is absent.
- **Fixed v1.0.8 audio stuttering & 49–63 ms MMCSS stalls (`placement.rs`, `dsp.rs`, `audio.rs`, `convolution.rs`):** Disabled Windows MMCSS `"Pro Audio"` by default (`LARP_AUDIO_MMCSS=0`, opt-in via `=1`) to eliminate Windows `SystemResponsiveness` throttling on DSP/APU threads, removed the `120 µs` DSP busy-spin loop, kept `DSP` unpinned at `TIME_CRITICAL (15)` (no contention with the 2 title audio threads pinned on the dedicated audio core), restored `XMA` workers to `TIME_CRITICAL (15)` with 6× faster `XMA_PARTITIONS` bitmask scanning and `500/600 ms` ring/hold buffers, and advanced reverb convolution history on DSP deadline bypass (`advance_history`) so reverb never glitches after a stall.
- **Fixed F10 overrides, DirectStorage cache cap & 16 GB RAM pagefile hitches (`portable.rs`, `main.rs`, `runtime/portable.rs`):** Stopped overriding non-`default` `settings.ini` `resolution`/`upscaler`/`upscaler_mode` with env vars (F10 changes now take full effect), raised minimum `LARP_DSTORAGE_CACHE_GB` floor to `24` GB so existing 15 GB caches aren't frozen at 4 GB, added `LARP_INFLATE_CACHE_MB=96` + `LARP_PIPELINE_BLOBS_MEMORY_MB=128` + `LARP_SLAB_1070=1` parity on `<=20 GB` RAM systems, throttled `sp-status` WDDM PDH `\GPU Engine(*)` queries from 1s to 8s, and paused launcher save-directory walks while in-game.
- **Studio Sunset Launcher & F10 UI + Smart Auto-Discovery & Save Protection:** Refreshed Studio Sunset launcher & F10 theme, updated SP icon and Discord link, instant automatic game attachment, automatic selection of the fullest existing shader cache and newest complete save across CMD/GUI profiles with pre-launch backup, torn-manifest save protection (`xgamesave`, ported from Vodka Is Better), and fixed root-level ZIP auto-updater with atomic rollback on error.

---

# SandyPascal 1.0.8 Beta — Bulletproof Audio, RAGE Worker Cap, Heapfeed Crash Fix & Universal Compatibility

Windows x64 portable update (`SandyPascal-v1.0.8-win64.zip`). No game files. Keeps full compatibility with existing shader and DirectStorage caches (`0 bytes` changed in `larp-shader`).

## Install

Extract the entire `SandyPascal-v1.0.8-win64.zip` into a fresh folder and run `SandyPascal.exe` (or update automatically via the launcher's built-in updater). Existing caches, profiles, and saves under `%LOCALAPPDATA%\SandyPascalEdition` are preserved automatically.

This release is distributed as a clean portable ZIP alongside `FILES.sha256` and `SHA256SUMS.txt`.

## What's new in v1.0.8 (Hybrid 37–39.1 Universal)

- **Bulletproof zero-dropout audio even at 1 FPS (`placement.rs`, `dsp.rs`, `audio.rs`, `dlssfg.rs`, `portable.rs`):** Moved real-time audio (`audEngine` mixer + lightweight `larp-dsp` reverb) into Windows MMCSS `"Pro Audio"` + `THREAD_PRIORITY_TIME_CRITICAL` on the isolated dedicated audio core (`0xc000` on 6C+/12T+, unpinned `TIME_CRITICAL + Pro Audio` on 4C CPUs), eliminating the `16.9–20.6 ms` DSP wake stalls (`queue_us`) caused by running DSP on busy render cores. Lowered heavy XMA decoders and `larp-frame-pacer` from `TIME_CRITICAL` to `THREAD_PRIORITY_HIGHEST` (so neither can preempt real-time audio), restored adaptive `2/3/4` XMA workers (`<=4T / <=8T / >8T`), raised default audio ring/XMA hold buffers (`500 ms` / `500–600 ms`), added `120 µs` hot spin-before-sleep on dedicated audio cores, and added a `5.0 ms` DSP emergency dry-passthrough deadline guard so the `5.33 ms` hardware quantum never underruns.
- **Fixed v1.0.7 loading crash on GTX 1060 / 4C CPUs (`heapfeed.rs` `single_overlap` slice panic):** Fixed `range end index N out of range for slice of length M` when an overlapping upload chunk is not 16-byte aligned (reproduced on GTX 1060 6 GB + Core i5-3570K + 16 GB DDR3, now covered by unit test `hybrid38_single_overlap_unaligned_span_does_not_panic`). Also switched default upload path from `LARP_HEAP_SCATTER=1, LARP_HEAP_GAP=8192` to `LARP_HEAP_SCATTER=0, LARP_HEAP_GAP=4096` (cutting per-call scatter bloat and `small.heap` CPU time by ~35% via `is_sorted_by_key` fast path).
- **RAGE `sysDependencyScheduler` active-worker cap (`LARP_RAGE_WORKERS=auto`, fixing 4C/8T micro-freezes in Issue #7 & high idle CPU):** Detours `0x4da4240` on Series X/S 1.0.2.1 to cap oversized shared worker pools (`<=4T -> 2`, `<=8T -> 3`, `<=12T -> 4`, `<=16T -> 5`, `>16T -> 8`, leaving small dedicated pools like audio untouched). Eliminates 14-thread cache-line ping-pong, drops GPU CPU-starvation (`a submission not yet sent`) to `0.0 ms`, and gives `larp-list` and `larp-submit-ahead` breathing room on 4C/4T (i5-3570K), 4C/8T (i7-3770K), and 8C/16T (Xeon E5-2689) CPUs.
- **Eliminated WDDM `copy_queue.Signal()` spikes (`host.rs`) & streaming unmap stalls (`sparse.rs`):** Removed redundant early `signal_copies()` per submission (cutting `tile_sig_us` from `7.3–8.7 ms` to `0.13 ms` and eliminating `40–79 ms` `prep_ms` hitches), added strict prelude flush ordering before any `copy_queue` spillover, kept `LARP_PRELUDE_UPLOADS=small` (`256 KB`) and `LARP_COALESCE_COPYBACK=0` by default for zero model flickering, and tightened calm-paced sparse unmap budget to `4` during urgent streaming `map` bursts.
- **CPU & GPU draw pipeline refinements (`draw.rs`, `pipeline/host.rs`, `host.rs`, `menu.rs`):** Added safe `constant_mid_span` bulk constant copy (checking both prior and later overlaps), lighter `mark_replay_needed_plane_pass()`, hoisted per-draw stage counters, 0.5 ms timer resolution (`NtSetTimerResolution`), new live-safe `SandyPascal Boost` F10 preset, and automatic `meshemu/skip-shadows.txt` sync in the launcher when `shadow_rendering = off`.
- **Honest GPU compatibility diagnostics for AMD Polaris (RX 400/500) on Windows:** Clarified launcher error messages and docs — AMD's Windows Adrenalin driver for Polaris (GCN 4) does not expose D3D12 Enhanced Barriers (`dx12: false`) and GCN 4 lacks hardware Wave32 (`lanes: 64`). On Windows, supported GPUs are NVIDIA GTX 10xx+ / RTX / P106, AMD RDNA 1+ (RX 5000–9000), and Intel Arc A/B; Polaris requires Linux (Mesa RADV + `vkd3d-proton`, experimental).

---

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
