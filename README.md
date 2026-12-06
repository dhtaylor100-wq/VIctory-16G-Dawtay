<p align="center"><img src="apps/victory/icon/icon.png" width="128" alt="16GB build icon"></p>

# VIctory 16 GB build

A build of [VIctory](https://github.com/Marvisak/VIctory) tuned to run an Xbox
Series title on a PC with **16 GB of system RAM**, from files you supply.

**This repository contains no game files, code or assets.** You need your own
copy of the game. Not affiliated with or endorsed by the game's developer or
publisher.

## What to expect (honestly)

Tested on one PC: Ryzen 7 9700X, Radeon RX 6800 XT (16 GB, Smart Access Memory
on), **16 GB RAM**, Windows 11, game files on an SSD.

- **15-23 fps** without frame generation (16-19 fps median in logged test runs);
  roughly 30-45 fps on screen with AMD Fluid Motion Frames.
- Driving around the map, a mission, shooting and basic tasks for 10+ minutes.
- **It stutters** (worst hitch in tests 0.13-0.38 s, down from 0.8-1.3 s) and
  **it glitches** (some odd textures and approximated lighting).
- Series S picture: 720p inside, upscaled to 1080p. Softer than Series X, but no
  streaks or smearing on moving things.

| Memory (this build, measured) | |
|---|---|
| System RAM | **16 GB is enough**: about 9-10 GB of it in use by the game at the peak |
| Committed memory | 23-25 GB, most of it in the page file: leave Windows' page file on (system managed, on an SSD) |
| Graphics card | 16 GB card, about 13-14 GB used; Resizable BAR / Smart Access Memory on |

The "40-46 GB / 64 GB recommended" figures further down are upstream's, for
their build on a 64 GB PC with the Series X profile; they do not apply here.

## What this build adds

Starting point: a fork that booted on a 16 GB PC but crashed (out of memory,
GPU faults) before it reached the world. Added here, over weeks of testing:

- Out-of-memory and GPU crash fixes (texture memory cap, freed-memory GPU
  faults, the 0 fps stall at area transitions).
- Memory management for 16 GB: buffers in the card's memory (Smart Access
  Memory), pooled and capped GPU-shared memory, throttled texture sweeps, a
  reworked texture/buffer split of the card. GPU-shared RAM 6.5+ GB -> 3.6-4.7 GB.
- Stutters: hitches from 1-2 s down to 0.1-0.4 s.
- Its own upscaler in place of the game's FSR 4, whose machine-learned passes
  cannot run here and left trails behind everything that moved
  (`crates/victory-gpu/src/upscale.rs`).
- A fix for rainbow-coloured light patches on foliage (`VICTORY_AMBIENT_HUE`).
- v1.1: a light TAA in the upscaler (the game's own jitter and motion vectors,
  variance-clipped so moving things leave no trail); the final 1080p image
  drawn at your window's size with a sharp bicubic + contrast-adaptive filter
  instead of Windows' bilinear stretch; sharper textures (`MIP_DROP` 3); the
  committed memory pool on (the GPU reads 3x more game memory in place: far
  fewer stutters in an hour-long play).
- Borderless fullscreen for frame generation; `victory-settings.txt` beside the
  exe for launchers that start it themselves.

## Run it

Download the zip from **Releases**. In VILauncher: *Import a project* -> paste
this repository's link, or *Build ZIP* -> the downloaded zip. By hand:

```
victory.exe run "<your dump>\game_scarlett_master.exe" --execute
```

The tested settings (`victory-settings.txt` at the repository root) are **built
into victory.exe** and win over switches a launcher sets on its own, so a build
from this repository runs as tested wherever it lands. The program prints which
launcher values it replaced at the top of its log. To change a setting, put a
`victory-settings.txt` beside `victory.exe` (one `NAME=value` per line): that file
wins over everything. `VICTORY_KEEP_ENV=1` lets the environment win instead. Needs Windows x64, an AVX2 CPU,
a D3D12 GPU with shader model 6.6 and mesh shaders (tested on AMD RDNA 2), and
Resizable BAR / Smart Access Memory on. Close other programs while playing.

## Build it

Pinned Rust toolchain (`rust-toolchain.toml`) and the MSVC build tools:

```
cargo build --release --locked -p victory --features diagnostics
```

The emulator logs where each frame's time and memory go, once a second; that
is how this build was tuned, with an AI coding assistant, and how you can keep
going.

## Upstream

Built on [VIctory](https://github.com/Marvisak/VIctory) and the codec_d /
cool_fox AMD fork of it (their notes follow below; contributors are credited
in the source). GPL-3.0-or-later.

---

# VIctory on an RX 7900 XTX

## Run the codec_d Windows build

Download and extract the Windows x64 ZIP from the [private releases](https://github.com/codec-d/cool_fox/releases/latest). Open PowerShell in the extracted folder and point the launcher at your own complete Xbox dump.

```powershell
$env:VICTORY_GAME_DIR = 'D:\Games\MyDump'
.\Play-VIctory.cmd pareto-residency
```

The launcher selects Series S and the RTX-tested residency settings. It builds its shader cache locally under `%LOCALAPPDATA%\VIctory\cache-pareto`. Set `VICTORY_CACHE_DIR` to reuse an existing cache outside the checkout. Windows x64, an AVX2 CPU, and a Direct3D 12 GPU with shader model 6.6 and mesh shader support are required.

To build from this checkout, install the pinned Rust toolchain and the MSVC C++ build tools with a Windows SDK, then run `cargo build --release --locked -p victory`. The same launcher finds `target\release\victory.exe`. The sections below describe the upstream AMD fork and its separate launcher.

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on Windows from files the user supplies.
This one is about **speed on AMD RDNA 3**: the world at 30 frames a second on
one PC, without giving up the picture. It is not there yet.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-25) - upstream's numbers, not this build's

Tested on one machine only: Windows 11, Intel i9-12900K, 64 GB RAM, Radeon
RX 7900 XTX, 1440p, the Series X profile.

| | |
|---|---|
| Menus, videos, loading screens | 30 fps |
| Prologue, indoors | 50-75 ms a frame (13-20 fps) |
| First mission with the boat | 46-53 ms (19-22 fps) |
| Street chase with many cars and people | 100-165 ms (6-10 fps), single frames far longer |
| Outdoors on foot, the camp | 60-90 ms |
| Flying | 42-57 ms |
| Longest session so far | 41 minutes, no crash |
| Memory | 40-46 GB of private memory: 64 GB of RAM recommended (upstream build; the 16 GB build above needs 16 GB) |

It started at 280 ms a frame in the same scenes two days earlier.

What is known to be wrong:

- Trees, plants and far buildings flicker outdoors in some places.
- Rooms with little direct light are too dark without `-RayTracing`.
- Textures of what just came into view appear late while the title streams.
- The first run with a new driver or a new build stutters while the driver makes
  pipelines (`victory warm` makes them ahead).
- Recording a frame in the world makes the title's own watchdog end it.

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned), the MSVC build
tools, and your own dump of the title.

```powershell
git clone https://github.com/avatarmanz/VIctory-7900XTX
cd VIctory-7900XTX
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --locked --profile diag -p victory --features diagnostics
scripts\play.ps1 -Exe <path of your copy's executable>
```

`scripts\play.ps1 -Safe` leaves out the newest, faster ways; try it first when
something is wrong. `-RayTracing` turns the title's ray-traced indirect light on.

Before the first run, ahead of time (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## What is different here

In short; the reasons and the measurements are in [docs/findings.md](docs/findings.md).

- **List calls are written down, not carried out, on the title's threads**
  (`VICTORY_THIN`): eight threads of ours translate them.
- **Submissions are prepared by a thread of ours and joined**
  (`VICTORY_ASYNC_SUBMIT`, `VICTORY_JOIN_PARTS`), with what can be spread over
  threads spread: refreshes, compares (AVX2), descriptor records, landings.
- **What shaders wrote comes back beside the write guards**, by the dwords that
  changed, on a thread of its own (`VICTORY_RELAY`, `VICTORY_LAND`).
- **Buffer fills that need bytes still on the card are done on the card**
  (`VICTORY_CARD_STEPS`) instead of waiting for it.
- **The title's writes are caught more cheaply**: one view opened at a fault,
  blocks that rest, places in the title's code that look before they write.
- **Textures go up on a copy queue of their own** and a slot shows one only after
  its upload ran, which also ended a device loss that came every 15 minutes or so.
- **Boats float**: textures that shaders write and the title's CPU reads go back
  to title memory (from fxceless and Geckomacabre, on by default here).
- **Frame record and replay** with per-pass times and shader variants compared
  turn by turn ([docs/replay.md](docs/replay.md)).

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  this one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
