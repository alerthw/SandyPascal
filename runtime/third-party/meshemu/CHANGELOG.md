# Changelog

## Made here: v1.5.1 (2026-12-30): CPUs without AVX2

- **Fix: `d3d12.dll` was built with `/arch:AVX2`** and stopped with 0xC000001D on CPUs without it. The setting is gone from
  `build.ps1`; nothing else changed.

## Made here: v1.5 (2026-12-23): the hooks' bookkeeping, and recordings that begin clean

- **Less processor time at every recorded call.** About 13,000 calls a frame of one title go through the command-list
  hooks, on up to six threads at once. A list's originals are one row now, its state is found by a hash of its address and
  holds what every hook reads in one cache line, and what a pipeline is, is remembered by thread instead of asked for under
  a lock all threads share. With eleven threads recording at once: 160 ns a draw instead of 470.
- **Fix: with Agility SDK 1.620 only a list's first recording was seen to begin.** That runtime gives a closed list another
  vtable, one for all closed lists of a type, and `Reset` was called through that one. Every later recording began with the
  root arguments, the stencil reference and the topology the one before had left. `Close` now hooks that vtable's `Reset`.
- **Fix: addresses used again.** A normal pipeline or command signature made where a freed mesh one had been was taken for
  it, and its draws were dropped.
- **Fix: setting the root signature that is already set keeps its arguments**, as D3D12 says; they were forgotten, and the
  pass that prepares a draw went without them.
- **Fix: another component's hook over these in a shared vtable** is no longer taken for the original: the two called each
  other for ever.
- `OMSetFrontAndBackStencilRef`: the one reference kept for batches is no longer in force after it.

## Made here: v1.4 (2026-12-22): corner draws with an index buffer

- **A corner shader can be drawn from an index buffer.** A corner draw runs the mesh shader once for each corner of each
  triangle slot, 384 times a group, most of them for a vertex a neighbour has already worked out. The vertex shader now
  also takes a number with bit 31 set as `group << 7 | vertex` and goes straight to that vertex, without looking for its
  triangle first. With such an index buffer the card works a vertex out once for the triangles around it. On a GTX
  1060, 61 shaders of one title: 29 % of the time of the corner draw, and every value the same (16.7 million).
- **What the index buffer has to hold is found by the converter** (`conv/src/recipe.rs`). The mesh shaders of a title find
  their triangles in one of a few ways and differ in where their buffers are. For each shader the converter looks for the
  one that names the same three vertices as the shader's own code for thousands of triangle slots of made-up memory, and
  writes it to the `.meta11` file (`ix`, twelve numbers). 4,693 of one title's 4,769 mesh shaders have one; the others are
  drawn as before. `meshemu-conv recipes <dump> <out>` lists them.
- `MeshemuIndexed` hands the emulator those numbers. The emulator writes the indices, many draws a pass, and draws with a
  DRAW_INDEXED signature while the mesh pipeline is bound. An emulator that does not ask gets the corner draws of v1.3.
- New picture test (`rowsx`): rows drawn from such an index buffer, and rows of plain corners through an indexed draw.

## Made here: v1.3 (2026-12-22): one conversion for every surface of a model

- **No more missing floors, walls and roads while shaders are converted.** Conversions were looked up by mesh shader
  and pixel shader. What is made in the vertex shader mode, and for corners, does not depend on the pixel shader (694
  mesh shaders of one title, each converted with two or more: the same files to the byte). A pipeline whose pair has no
  conversion now takes another's of its mesh shader, when it is created. In the run that showed it 1,367 pairs were
  converted late; 1,348 of them had been there all along under another surface's name. Where the driver refuses the two
  shaders together, or the vertices go through scratch, the pair gets its own as before.
- **The converter takes what was asked for last first**, one pair of a mesh shader, several at once (a quarter of the
  processor's threads, 4 at most; `--jobs N`), and no longer at low priority: beside a game that fills the processor it
  stood still (99 pairs in six minutes; 921 take 26 s on 8 threads with the game closed).
- What it has made is used while it goes on, and a pair that an earlier session left half done or not done at all is
  asked for again.
- The log says how many mesh pipelines were made as corners, emulated, empty, and with another surface's conversion.
  `MeshemuCounts` hands the emulator the same numbers and the mesh draws dropped so far.
- New picture test: a conversion under another surface's name, one that fits and one that does not.

## Made here: v1.2 (2026-12-22): shorter corner shaders, 64 MB of scratch, no groups lost

- **Corner shaders: the first run only works out the triangle.** A corner runs the mesh shader twice, first to learn
  which vertex it is, then as that vertex. The first run is now cut down to the primitive count and the three indices
  (`conv/src/slice.rs`), also where the shader compiler kept vertex values in the register of the packed indices. On
  the shaders of one title (4,707 programs): 18 % fewer steps and 24 % fewer memory reads for a corner that is drawn,
  58 % and 69 % fewer for an empty slot (the middle program). On a GTX 1060, 59 of them: the vertex work takes 71 % of
  the time it took (the middle program 80 %). The idea of cutting the first run is PIVOPASCAL's (lex021).
- **38 more programs drawn as corners**: those whose only wave operation asks whether all threads are in one cell.
- **Scratch space: 64 MB instead of 256 MB** of video memory. Programs that need it hold 11,900 groups or more; four
  hold 2,016 to 2,788.
- **Indirect draws no longer lose the groups past what scratch holds.** Such a record is drawn in windows, each for
  the next groups of it (`EmulateIndirect`, ABI v12).
- New: `meshemu-conv check <dump>` runs every corner shader's old and new form on made-up memory and compares all
  they write. The picture test also draws the title's shape of mesh shader, as corners, directly and indirectly.
- `convert.py` is no longer run by the proxy: it writes version 10 files, for 256 MB of scratch.

## GTX10 pack v1.1 (2026-12-08): command lists with Agility SDK 1.620

- **Fix: "a host command list did not close" with the Agility SDK 1.620.** That runtime gives every command
  list a vtable of its own on the heap, and meshemu kept hooked vtables one by one in 8 places: from the 9th
  list on, lists were not hooked, their DispatchMesh went to the runtime's "unsupported" stub and Close
  failed (E_FAIL). Vtables are now kept by kind (QueryInterface and GetType, slots 0 and 8) and original, so
  every list of a known kind is hooked, and a vtable not found by address takes its kind's original. The
  debug layer and DRED hid the bug (they wrap the lists, one vtable). Windows 10 needs this runtime.

## v0.3.1-beta (2026-11-03): drag-and-drop install

- **Install by dragging one folder:** the release zip now mirrors the game folder. Drag its `End` folder
  into the game folder (Steam: Manage → Browse local files) and start the game; no script, Python or
  download. Uninstall by deleting `End\Binaries\Win64\d3d12.dll` and `End\Binaries\Win64\meshemu`.
- **DirectX Shader Compiler bundled:** the package includes the official DXC 1.8.2502 `dxcompiler.dll`
  (open source; its licenses are in `meshemu\tools\dxc-licenses`). `dxil.dll` is no longer needed:
  `meshemu-conv.exe` signs shaders with `dxcompiler.dll`'s own validator when `dxil.dll` is absent, with
  byte-identical results.
- The docs are in `End\Binaries\Win64\meshemu`. `install.ps1` / `uninstall.ps1` remain in the repository for
  a scripted install from a built package (`dist\<name>`).

## v0.3.0-beta (2026-11-03): no Python, mesh shaders precached from the pak

- **Python is no longer needed.** The shader converter is now `meshemu-conv.exe`, a self-contained Rust
  port of `convert.py` (`conv/`) that calls DXC's `dxcompiler.dll` and `dxil.dll` directly. It produces
  byte-identical shaders (checked on the 32 game pairs in VS mode, the fallback scheme, chunked draws and
  16-bit lowering). The installer no longer checks for Python and removes the old `convert.py` and
  `dxasm.exe` from `meshemu\tools`.
- **Precache:** at the first start and after game updates, every mesh shader in the game's pak is converted
  ahead of time, in the background (`meshemu\precache`; about 10 seconds for 3,344 mesh shaders on 40
  threads). New areas and changed settings no longer show missing geometry while their shaders convert.
  2,639 of the mesh shaders run as vertex shaders and are precached; the rest (groupshared memory,
  per-primitive outputs) still convert per pair when the game first uses them. On GPUs without native 16-bit
  ops the game's other 16-bit shaders are lowered ahead of time too.
- A `DispatchMesh` too large for the patch's working buffer is now drawn in several pieces instead of
  losing the groups past the limit. `meshemu.log` shows a `split into N chunks` line when this happens. The
  converted shaders get each piece's group offset, so the game's shaders see their original group ids.
  `ExecuteIndirect` mesh draws are still clamped, because their size is only known on the GPU. The largest
  draw seen in the game fits in the buffer, so this is a safeguard. It is also a step towards a smaller
  working buffer on 4 GB cards. The idea comes from lonewolf0622's DirectMesh (see
  THIRD_PARTY_NOTICES.md).
- The converted shader cache moved to a new format (`*.cs10/.vs10/.meta10`); shaders are reconverted once.

## v0.2.0-beta (2026-10-31): Pascal and earlier GPUs

- Runs on GPUs without native 16-bit shader math, such as Pascal; tested on an NVIDIA Quadro P1000. Before,
  the game crashed with "Fatal error" while loading on these GPUs, because a particle compute shader of its
  own could not be created, and 9 of the 26 mesh shaders stayed invisible.
  - The converter rewrites 16-bit-float typed buffer loads as 32-bit loads (identical results), so all mesh
    shaders convert for every GPU.
  - When the GPU rejects one of the game's own pipelines for needing native 16-bit math, the patch rewrites
    the shader (`convert.py --lower16`, cached in `meshemu\cache\lower16`) and retries.
- The working buffer shrank from 768 MB to 256 MB of VRAM, which matters on 4 GB cards. It now only holds
  triangle indices; the largest draw seen needs about 220 MB.
- Diagnostics: every pipeline the GPU rejects is logged in `meshemu.log` with its shaders' required-feature
  flags, and the shaders are saved to `meshemu\dump\failed\`. The GPU's shader model, 16-bit, ray tracing
  and VRS support are logged at startup.
- The converted shader cache moved to a new format (`*.cs9/.vs9/.meta9`); older cache files are ignored and
  shaders are reconverted once.
- Performance on the P1000 (Lowest, TAA): 24 FPS at 1080p with 50% render scale, 28 FPS at 720p with 66%.

## v0.1.0-beta (2026-10-30)

First public beta.

- `d3d12.dll` proxy: reports feature level 12_2 and mesh shader tier 1 on GPUs that lack them (no game exe
  patch), and emulates `DispatchMesh` and `ExecuteIndirect(DISPATCH_MESH)`.
- Shader converter: runs each mesh shader as a vertex shader and writes the triangle indices with a small
  compute version of it. Shaders that do not fit that pattern fall back to a compute pass that also stores
  the vertices. All 32 mesh/pixel shader pairs seen in testing use the fast path.
- Background conversion with a cache. Pipelines appear as soon as their shaders are converted, without a
  restart.
- Installer and uninstaller with Steam and Epic detection. DXC 1.8.2502 is downloaded from Microsoft's
  release.
- Tested on an NVIDIA TITAN V only: about 42 FPS at 1440p High and 51 FPS at 1080p High at a busy outdoor
  spot.
