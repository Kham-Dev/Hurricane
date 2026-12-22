# Hurricane

High-performance Windows Direct3D 12 compatibility runtime and native Vice-styled desktop launcher.

## Highlights
- **Direct3D 12 & Shader Suite**: Enhanced-barrier D3D12 translation layer with pre-compiled DXC shader replacements and Fat-LTO `x86-64-v3` release builds.
- **Upscaling & Frame Generation**: Native support for NVIDIA DLSS / DLSS-G (2x–6x), AMD FSR 3.1 / FSR 4, Intel XeSS, and built-in Motion-Vector Frame Generation (MVFG 2x–6x) with automatic `FSR → MVFG` handoff above 2x.
- **In-Game Overlays**: Edge-to-edge full-screen F10 settings menu and compact/full Top-Right F9 performance overlay.
- **Display & Controls**: Built-in aspect-ratio & ultrawide support across 24 presets, live Unlimited FPS / cap control, and native keyboard + mouse & controller support.

## Building
```powershell
$env:LARP_BUILD = "Hurricane-v1.1.0"
cargo build --release -p hurricane-launcher --bin Hurricane
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3"
$env:CARGO_PROFILE_RELEASE_LTO = "fat"
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "1"
cargo build --release -p larp --bin larp-hurricane
```

## License
See [LICENSE](LICENSE).
