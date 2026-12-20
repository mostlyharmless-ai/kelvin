# Build and test Kelvin

Use a Rust toolchain with the 2024 edition. Machine-specific settings go in `.cargo/local.toml`, which is git-ignored: copy `.cargo/local.toml.example` and set the build directory, the KiCad source checkout (`KELVIN_REF`), the oracle output (`KELVIN_ORACLE`), the gate data root (`KELVIN_DATA`) and a private KiCad settings folder (`KELVIN_KICAD_CONFIG`). Without `KICAD_CLI`, the gates use `kicad-cli` on the `PATH`, then the macOS app.

## Build from source

Run these commands from the repository root in a POSIX shell.

```sh
export CARGO_TARGET_DIR="$HOME/kelvin-build/target"
cargo build --locked --bin kelvin-app --bin kelvin
```

Set `CARGO_TARGET_DIR` to the same folder as `build.target-dir` in `.cargo/local.toml`, or leave both unset to build in `target/`.

A source build uses the stock libraries from a KiCad 10 installation. Set `KICAD_STOCK_DATA_HOME` to its `share/kicad` directory. For the following examples, set `PROJECT` to the absolute path of a copy of a `.kicad_pro` file.

```sh
"$CARGO_TARGET_DIR/debug/kelvin-app" "$PROJECT"
```

## Run a design rule check

The installer leaves your `PATH` unchanged, so call the bundled CLI by its full path. Each release ships KiCad's demo projects.

| Platform | CLI | Demo projects |
| --- | --- | --- |
| macOS | `/Applications/Kelvin.app/Contents/MacOS/kelvin` | `/Applications/Kelvin.app/Contents/SharedSupport/demos` |
| Windows | `Kelvin\bin\kelvin.exe` | `Kelvin\share\kicad\demos` |
| Linux | `Kelvin/bin/kelvin` | `Kelvin/share/kicad/demos` |

The app bundle and the Linux folder run from any location. Copy the PIC programmer demo to a writable folder and run the check there. On macOS:

```sh
KELVIN=/Applications/Kelvin.app/Contents/MacOS/kelvin
cp -R /Applications/Kelvin.app/Contents/SharedSupport/demos/pic_programmer .
cd pic_programmer
"$KELVIN" version
"$KELVIN" pcb drc -o report.txt pic_programmer.kicad_pcb
```

`version` prints `0.2.0`. The check prints the following result for the unmodified demo.

```text
Found 0 violations
Found 0 unconnected items
Saved DRC Report to report.txt
```

Kelvin keeps its settings apart from KiCad's: `~/Library/Preferences/kelvin/10.0` on macOS, `%APPDATA%\kelvin\10.0` on Windows and `~/.config/kelvin/10.0` on Linux. Caches go under `~/Library/Caches`, `%LOCALAPPDATA%` or `~/.cache`.

## Capture a window without opening it

```sh
"$CARGO_TARGET_DIR/debug/kelvin-app" --scene default --size 1440x900 --scale 2 --at 1 \
  --snap board.png "$PROJECT"
```

Use `--script FILE.json` to replay timed input. Use `--strip` to tile the frames of a transition into one image.

## Tests

```sh
cargo test -p kelvin-app --bin kelvin-app
cargo test -p kelvin-render --lib
cargo xtask comments
```

The round-trip and oracle checks compare Kelvin’s output with KiCad on its demo and test projects. [AGENTS.md](../AGENTS.md) describes the reference data, environment variables and verification rules.

`kicad-cli` gets KiCad's stock symbol and footprint tables in its private settings folder on first use. Two gates need one download, after which every gate runs offline:

- `cargo xtask kipy`: run it once with `KELVIN_OFFLINE=0` to build `<KELVIN_DATA>/kipy-venv` from the hashed pins in `xtask/fixtures/kipy/requirements.txt`. The wx venv of `kipy-wx` needs a wxPython wheel, which PyPI has for Windows and macOS only.
- `cargo xtask pcbnew-compare --plugins`: extract the zips listed in `xtask/fixtures/pcbnew/plugins.txt` to `<KELVIN_DATA>/plugin-fixtures/x-<identifier>-<version>`, after checking each sha256.

## Code map

| Path | Responsibility |
| --- | --- |
| [crates/engine](../crates/engine) | KiCad files, design model, geometry, commands and checks |
| [crates/render](../crates/render) | wgpu scenes, camera, pipelines and PNG output |
| [crates/app](../crates/app) | Desktop application, canvas, panels and theme |
| [crates/cli](../crates/cli) | Command line, MCP server and sessions |
| [crates/ax](../crates/ax) | Agent tools, code execution and exports |
| [crates/api](../crates/api) | KiCad IPC and Python integration |
| [crates/plugins](../crates/plugins) | JavaScript plugin host and permissions |
| [xtask](../xtask) | Corpus comparisons, benchmarks and packaging |
| [vendor/rune](../vendor/rune) | Rune user interface library |

See the [architecture](plans/2026-11-16-agent-native-eda.md) and [build notes](building.md).
