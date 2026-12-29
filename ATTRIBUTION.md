# Attribution & Third-Party Notices

**SandyPascal** is free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)).

> **No game files, copyrighted assets, cryptographic keys, or proprietary GPU/vendor runtime DLLs are distributed in this repository or its releases.** Users must supply their own legally obtained local title files.

## Upstream Projects & Contributors

- **VODKA** (`skuza-oss/vodka`, local revision `17701b7`, plus v0.9.1 memory/heap release fixes `f1a64c91` / `5c40aa0c`) — base D3D12 / HLE compatibility runtime, GPL-3.0-or-later.
- **Tequila** (`recompdev/tequila`, GPL-3.0-or-later) & **larp-more-better** (GPL-3.0-or-later) — surgical Rust recompilation (`runtime/crates/larp-recomp`), shared-mode WASAPI audio buffer floor (`audio/device.rs`), APU/XMA/XMem/HLE optimizations, precipitation/weather cycle fixes (`rain.rs`, `weather.rs`), sparse tile batching & residency filtering (`sparse.rs`, `residency.rs`, `pieces.rs`), mip upload pacing (`48 MiB/frame`), and off-frame heap release (`heaps.rs`).
- **sov87 / maxdoorman** (`larp-weather-fix`) — seasonal dynamic weather scheduling fixes, GPL-3.0-or-later.
- **Darner / Vodka Continued** — residency priority protection (`title_heap`) and ultrawide/vignette references, GPL-3.0-or-later.
- **SandyPascal Contributors** — Sandy Bridge / Ivy Bridge AVX1 AOT instruction lowering & native AVX1/SSE4.2 SIMD fast paths, Pascal software mesh-shader expansion & isolated legacy Wave64 fallback, hybrid XMA scheduling, RTSS-proof software-composited WebView2 launcher, and F10 Sunset overlay.
