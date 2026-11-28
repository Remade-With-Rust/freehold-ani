[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![release](https://img.shields.io/github/v/tag/Remade-With-Rust/freehold-ani)](https://github.com/Remade-With-Rust/freehold-ani/tags)
[![pure Rust](https://img.shields.io/badge/pure-Rust-b7410e.svg)](#release-status)
[![remade with rust](https://img.shields.io/badge/remade--with--rust-portfolio-orange.svg)](https://github.com/remade-with-rust)

### In The Wild
> [MATA Network](https://mata.network) ships Freehold Ani as part of its default creative toolkit, providing sovereign resources in a distributed cloud.

Freehold tools run locally and keep files on the user's machine: no account and no upload. Freehold Ani runs as a desktop app, and an agent can drive it over its CLI and its MCP server.

MATA builds Freehold into its tooling. **Download:** Windows and Apple silicon Mac builds, with SHA-256 checksums, are on [mata.network/freehold/#ani](https://mata.network/freehold/#ani) and on this repo's [Releases](https://github.com/Remade-With-Rust/freehold-ani/releases) page.

# Freehold Ani

## Logo and character animation, and sprites.

Freehold Ani is a timeline animation tool for logos, characters and sprites. It is written in pure Rust. It saves `.free-ani` and exports Lottie, SVG frames, animated GIF, video, sprite sheets, PNG sequences and HTML canvas.

## On Remade With Rust crates

Round -3 moved Ani's JPEG import, its sound and export crates. **The losses and the fallback kept are in the table too.**

| component | replaced | gated on | result | trade-off |
|---|---|---|---|---|
| `rusty_jpeg` 0.4.14 (recover) | rusty_jpeg 0.4.7, with zune-jpeg for damaged files | 2,505 JPEGs, including 96 DCT images from 6 real PDFs | 0 lost, 0 panics; intact files identical (522 clean, 80 PDF images); 157 gained (8-bit arithmetic, 12-bit, damaged copies zune refused); damaged copies +5.3 dB closer to the clean source on average | **95 damaged copies are worse by over 1 dB**, mostly cuts at 85-99 %, where rusty_jpeg greys rows zune-jpeg still decoded. **zune-jpeg kept as the fallback** for files rusty_jpeg refuses even when recovering: without it, 170 were lost (164 cut right after a scan header) |
| `rff` 0.9.1, `rusty_vorbis` 0.1.5 | rff 0.6.3, rusty_vorbis 0.1.3 | 1,921 files through sound import; demo export to MP4, MOV and WebM | identical on all 120 that decode, the same 1,801 refused; video and Opus packets identical | faststart MP4 export now spools samples to a temp file instead of memory; a crash mid-export could leave one behind |
| `rusty_aac` 2.3.0 | rusty_aac 2.1.1 | MP4 export against the WAV export of the same sound | 58.97 dB against the WAV (41.44 dB on 2.1.1); same timing and length | — |

## Release status

- **Early preview:** expect rough edges and keep copies of important files. Release builds are not code-signed yet, so Windows SmartScreen and macOS Gatekeeper warn on first launch.
- **Permissive licence:** MIT OR Apache-2.0.
- **Pure Rust:** the app, its CLI and every house crate in the table are written in Rust.
- **Signed releases:** every release is a signed `freehold-ani-*` tag. This one is `freehold-ani-v0.2.1-3`.
- **Built and tested:** `build-freehold -Test` on the tag's commit: 1,109 passed, 0 failed, 7 ignored.
- **Binary scan:** `scan-binary` found no third-party brand names or links in either program.
- **Supply chain:** `cargo audit` on round -2: 0 vulnerabilities, 6 allowed warnings. `cargo deny` advisories, licences, sources and bans: ok.
- **Gated before it moved:** before each crate move, the old build and the new one ran side by side on the same files. Anything the new crate lost is in the table above, with the fallback that was kept or the reason none was.

## Drive it from an agent

Every Freehold CLI has the same shape:

```sh
freehold-ani-cli commands [FILTER]            # every command, its id and its parameters
freehold-ani-cli describe <command-id>        # one command's full parameter schema
freehold-ani-cli run --in logo.free-ani --cmd '<command-id>={...}'
freehold-ani-cli script steps.jsonl --in logo.free-ani --save logo.free-ani
freehold-ani-cli mcp                          # MCP server on stdio, headless
```

Commands are the API: the menu items are thin wrappers over the same command ids. Read `commands` first rather than guessing ids. A headless session's work is lost when the process exits unless you save.

**MCP.** `freehold-ani-cli mcp` serves Ani's commands on stdio; its tools are `freehold_ani_*`. Ani has no network control channel, so MCP is headless only. Plug-ins are off until a person turns them on: a plug-in an agent installs over MCP waits, off.

## Build from a tag

Build from the latest `freehold-*` tag. Its `Cargo.toml` takes the craft-libs crates from folders beside it (the `[patch."https://github.com/storytold/craft-libs"]` section, and `[patch.crates-io]` for vendored crates): `../craft-libs-b72cb4d` (tag `freehold-craft-libs-b72cb4d-1`). Each is a tag of [freehold-craft-libs](https://github.com/Remade-With-Rust/freehold-craft-libs); check them out beside the tool before you build.

```sh
git clone https://github.com/Remade-With-Rust/freehold-ani
git -C freehold-ani checkout freehold-ani-v0.2.1-3
git clone https://github.com/Remade-With-Rust/freehold-craft-libs craft-libs-b72cb4d
git -C craft-libs-b72cb4d checkout freehold-craft-libs-b72cb4d-1
cd freehold-ani
cargo build --release --locked
```

Official releases also set the optional `CRAFT_FONTS_DIR` build input to a craft-fonts checkout; NOTICE lists the fonts that embeds. LICENSE-MIT, LICENSE-APACHE and NOTICE are on the tag.

## The Remade With Rust ecosystem

<!-- ORG BOILERPLATE — keep identical across repos -->

**Remade With Rust** is an initiative by **[Mata Network](https://www.mata.network/)**
to rebuild essential C and C++ tools in Rust — for the memory safety, the
predictable performance, and the freedom of a permissive license. Each project
keeps the wire protocols and file formats people already use, in Rust code
you can depend on.

We build the core in the open, test it against real files, and open-source it
so the community can extend it. No copyleft. No surprises. Just the tools we rely on, made faster and
safer.

| Project | What it is |
|---|---|
| 🎬 **[remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs)** | **Our FFmpeg alternative.** Drop-in `ffmpeg` and `ffprobe` binaries — demux → decode → filter → encode → mux, rebuilt as composable Rust crates with **zero GPL/LGPL**. Apache-2.0. `rusty_h264` is its H.264 codec. |
| 🧠 **[FFAI](https://github.com/Remade-With-Rust/FFAI)** | **Our sister project: media *for* AI.** "The AI media toolkit, remade with rust." Embedded ASR + TTS (**Mercury**), OCR (**Carmenta**) and vision-language captioning (**Argus**) behind an ffmpeg-style, swap-by-name architecture — no Python, no CUDA. MIT OR Apache-2.0. |
| 🌐 **[Mata Network](https://www.mata.network/)** | **The home page.** *"Stop sacrificing your privacy for convenience."* Sovereign, self-hostable privacy infrastructure — wallet & identity, password manager, contact manager, and a browser extension that stops information leaking as you browse. Remade With Rust is its open-source arm. |

→ All projects: **[github.com/Remade-With-Rust](https://github.com/Remade-With-Rust)**

<!-- /ORG BOILERPLATE -->

## License

MIT OR Apache-2.0, at your option ([LICENSE-MIT](https://github.com/Remade-With-Rust/freehold-ani/blob/freehold-ani-v0.2.1-3/LICENSE-MIT), [LICENSE-APACHE](https://github.com/Remade-With-Rust/freehold-ani/blob/freehold-ani-v0.2.1-3/LICENSE-APACHE)).

Copyright notices for all code in this app, including code it builds on, are kept unchanged in the licence files and [NOTICE](https://github.com/Remade-With-Rust/freehold-ani/blob/freehold-ani-v0.2.1-3/NOTICE) on every release tag. Other projects' names and logos were removed from this build.

Adobe, Adobe Animate and Flash are trademarks of Adobe Inc. Freehold Ani is an independent, clean-room project, not affiliated with, endorsed by or derived from Adobe; those names appear only to describe compatibility.

Third-party material bundled with the program is listed in [NOTICE](NOTICE), with the per-item list in ATTRIBUTION.md. The licence files are on the tag.

## About Mata Network

Freehold Ani is part of the [remade-with-rust](https://github.com/remade-with-rust)
portfolio from [Mata Network](https://www.mata.network/): the default creative
toolkit for MATA's sovereign, distributed cloud.
