# Changelog

## 2.5.1

- Restored the original Vice Dark-Navy / Pink / Cyan / Blue Setup UI theme while keeping only the green DukkanGames Setup app icons so customers can tell Setup apart from DukkanGames Port.
- Fixed Agility SDK 620 PE data exports (`D3D12SDKVersion` and `D3D12SDKPath`) in the embedded `dukkan-gpu-probe` helper so Windows 10 and Windows 11 builds before 24H2 load the bundled `D3D12Core.dll` accurately.

## 2.5.0

- Upgraded the Setup Wizard for **DukkanGames Port v1.0 Single-Package Dual-Engine** (Direct Native Engine + Classic Compatibility Engine): fresh installs now resolve and verify `v1.0.0-dukkangames.1` automatically with Ed25519 signature verification and materialize `DukkanGamesClassic.exe` cleanly.
- Embedded standalone **Agility SDK 620 GPU probe** (`dukkan-gpu-probe.exe.zlib` + `d3d12core.dll.zlib`) for preflight ReBAR / GPU upload capability detection and safe upgrade preflight checks with zero BIOS/VBIOS nag copy.
- Refreshed Light-Green Studio EN/AR RTL UI with updated DukkanGames branding icons and default-ON dual Desktop & Start Menu shortcuts (`Grand Theft Auto 6.lnk --quick-play` with `game-icon.ico` + `DukkanGames Port.lnk`).
- Hardened CI release workflow with Ed25519 post-sign verification and published-release overwrite protection.

## 2.4.3

- Stabilize R2 edge download throughput and prevent endless slow-chunk reconnect loops: align chunk size to Cloudflare Edge 16 MiB cache blocks (`16 MiB` chunks), tune parallel HTTP/1.1 connections to `8` streams with a `128 KiB/s` slow-chunk floor, and add per-host slow-fallback mode (`180s` cooldown after 2 slow events, `max_slow_swaps = 1`) so genuinely slow or throttled connections finish smoothly without repeatedly aborting active transfers.

## 2.4.2

- Eliminate Step 4 download speed instability and mutex freezes: decouple disk writes from the shared transfer mutex, remove synchronous `FlushFileBuffers` (`sync_all`) calls from per-chunk checkpoints (async background compact journal flushes), and maintain `O(1)` incremental progress counters across files.
- Add slow-stream detection and automatic reconnect swapping for sluggish R2 chunk streams while falling back cleanly on genuinely constrained internet connections, increase parallel HTTP/1.1 connections to `12`, and smooth the UI speedometer with a 5-second rolling sample window across files.

## 2.4.1

- Fix CDN `HTTP 401` downloads when `Setup\activation.json` holds an older pre-Ed25519 receipt while `Port\activation-receipt.json` is already Ed25519-signed (automatically heals and upgrades the Setup receipt cache, or prompts on Step 3 for a one-time refresh if neither file holds an Ed25519 signature).
- Abort Step 4 download and Repair Files immediately on `HTTP 401` without flooding empty `.part` files, tripping mirror cooldowns, or reporting a false `100%` progress bar when files fail.

## 2.4.0

- Added `v0.8.0` Dukkan Engine support.
- Isolated `cache-v06` alongside existing cache paths during extraction and updates.
- Pruned stale `shader-replace/` directories cleanly before extracting updated ZIP archives so obsolete shader overrides are removed while protected user files remain untouched.
- Added pre-extract `save-backups` mirroring for automatic save-file vault protection under `%LOCALAPPDATA%\DukkanGames\Port`.
- Updated Step 5 EN/AR copy (`portReadyDesc`) to explain the Stage 1 -> Stage 2 shader/pipeline preparation flow and save-file vault protection.
