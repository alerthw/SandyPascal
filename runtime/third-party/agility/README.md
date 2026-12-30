# Agility SDK runtime (`D3D12\`)

`D3D12Core.dll` from Microsoft's **Agility SDK 1.620.2** (package
`Microsoft.Direct3D.D3D12` on nuget.org, `build/native/bin/x64`; redistributable).

The layer needs D3D12 **enhanced barriers** (`D3D12_OPTIONS12.EnhancedBarriersSupported`)
and `ID3D12Device10`. Windows 11 24H2 and newer ship those in the system runtime;
**Windows 10 and older Windows 11 builds do not**. With this folder beside
`vodka.exe`, the loader asks for the Agility runtime instead of the system's, so
the layer makes a device on those older systems too.

- File version: `1.620.2.0.20261106.5`
- Loaded by the D3D12 loader through the `D3D12SDKVersion` / `D3D12SDKPath`
  exports `apps/larp/build.rs` writes; `apps/larp/src/agility.rs` picks the
  version and explains the choice in the log.
- `LARP_AGILITY=0` opts back to Windows' own runtime (needs 24H2+).
- Verified on a GTX 1080 Ti: device made, world entered, ~4k draws, no device
  removal. The pascal-gtx10 pack's "Agility crashes GTX 10 at world entry" note
  predates 1.620.2 and does not reproduce here.

`scripts/build.ps1` copies this folder to `engine\D3D12\` in the package.
