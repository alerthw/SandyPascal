# Attribution & Third-Party Notices

**SandyPascal** is free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)).

> **No game files, copyrighted assets, cryptographic keys, or proprietary GPU/vendor runtime DLLs are distributed in this repository or its releases.** Users must supply their own legally obtained local title files.

## Upstream Projects & Contributors

- **[PascalVice](https://github.com/CheatoOfficial/PascalVice)** (`CheatoOfficial/PascalVice` v0.9.22 / `BudgetVice` 1.0.0 / `VODKA` 0.9.1 / `meshemu` v1.5.1, GPL-3.0-or-later) — upgraded D3D12 / HLE compatibility runtime base, indexed corner mesh-shader emulation (`meshemu v1.5.1` built without `/arch:AVX2`, 64 MB scratch), promoted replacement shader pack (`cbvs`/`srvs`/`tsrvs`/`tuavs`), tiled alias pool (`LARP_ALIAS_TILED_KINDS`), smooth present/copy/sync pacing (`LARP_SMOOTH_*`), `VGLALALA/vodka-rdna` native SEH AMD compiler guard & RDNA2/3/4 translation fixes, `deVIant-2` particle TDR & moonlight fixes, `LARP_SIM_STEP_CAP_MS`, live F10 `lighting_preset` (`ambient-live.txt`), and crash-safe offline `prepare-shaders` (`Balanced`/`Fast`/`Full`).
- **VODKA** (`skuza-oss/vodka`, GPL-3.0-or-later) — upstream D3D12 / HLE compatibility runtime.
- **Tequila** (`recompdev/tequila`, v1.0.0, GPL-3.0-or-later), **larp-more-better** (LMB v0.9.1, GPL-3.0-or-later), **VK** (v0.9.2, GPL-3.0-or-later), and **Prosecco** (v6.5, GPL-3.0-or-later) — native PC audio subsystem (`runtime/crates/tequila-sound`: XMA2, Opus, convolution reverb, endpoint/COM proxy, and Pro Audio scheduling, adapted with Sandy Bridge / Ivy Bridge AVX1 & SSE2 reverb dispatch), surgical Rust recompilation (`runtime/crates/larp-recomp`), unified `SysDependency` LIFO job futex (`hooks.rs`), 5-tier tight-VRAM guard (`stream6.rs`), XMem/HLE optimizations, pause-menu Exit Game (`exit_game.rs`), cursor-accurate pause map markers (`mapmark.rs`), dusk GI flicker & NaN/Inf guards (`34fb51b8a0312e82.compute.hlsl`), precipitation/weather cycle fixes (`rain.rs`, `weather.rs`), sparse tile batching & residency filtering (`sparse.rs`, `residency.rs`, `pieces.rs`), mip upload pacing, and off-frame heap release (`heaps.rs`).
- **Larp-Navi** (`kazin1898/Larp-Navi`, GPL-3.0-or-later) — AMD RDNA shader guardrails (`amd_branches.rs`).
- **sov87 / maxdoorman** (`larp-weather-fix`) — seasonal dynamic weather scheduling fixes, GPL-3.0-or-later.
- **Darner / Vodka Continued** — residency priority protection (`title_heap`) and ultrawide/vignette references, GPL-3.0-or-later.
- **SandyPascal Contributors** — Sandy Bridge / Ivy Bridge AVX1 AOT instruction lowering & native AVX1/SSE4.2 SIMD fast paths, Pascal software mesh-shader expansion & isolated legacy Wave64 fallback, hybrid XMA scheduling, RTSS-proof software-composited WebView2 launcher, and F10 Sunset overlay.
