# Mesh patch (`d3d12.dll`)

GTX 10 cards have no mesh shaders. This `d3d12.dll` sits beside the engine and turns every mesh draw into work such a
card can do. Without it most of the world is missing.

First written by **JamieTheAnything** as the FF7:Rebirth Mesh-Shaderless patch ("meshemu"), extended by **cicicitroen**
and contributors for the pascal-gtx10 pack, and again here. GPL-3.0, like the rest. Based on cicicitroen/pascal-gtx10,
`meshemu/` at commit 00422be9; the versions 1.2 to 1.5 in `CHANGELOG.md` were made here on 22 and 23 December 2026.

| Folder | What it is |
|---|---|
| `proxy/` | the `d3d12.dll` (C++) |
| `conv/` | `meshemu-conv.exe`, which converts the shaders in the background (Rust) |
| `bin/` | both, ready built, with Microsoft's shader compiler and the lists they read: what the package takes |
| `tests/` | draws a test scene with and without the patch and compares the pictures (`build.ps1 -Tests`) |
| `docs/` | how it works, and the original read-me |

`build.ps1` builds both programs into `bin/`. The patch looks for the converter in `meshemu\tools` beside itself, so it
lies there in `bin/` too.
