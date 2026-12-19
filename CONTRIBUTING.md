# Contributing to Kelvin

If you can show us a board that opens differently in KiCad, a shortcut that gets in your way, or a step missing from the docs, you can help improve Kelvin.

## Tell us what you found

[Search existing issues](https://github.com/hridaya423/kelvin/issues) first. If someone has reported the same problem, add your example there.

- [Report a bug](https://github.com/hridaya423/kelvin/issues/new?template=bug.yml) with your Kelvin version, operating system and steps we can repeat.
- [Report a slowdown](https://github.com/hridaya423/kelvin/issues/new?template=performance.yml) with the operation, hardware and timings.
- [Request a feature](https://github.com/hridaya423/kelvin/issues/new?template=feature.yml) by describing the task and what would make it easier. For a large change, share the idea before you start coding.

Issues are public. Try reproducing the problem with the bundled PIC programmer demo. If it only happens on your design, work on a copy and remove private data before sharing files, logs or screenshots.

## Make a change

Fork Kelvin and branch from `main`. The [code map](docs/development.md#code-map) points to the crate that owns each part of the app. For a documentation fix, check the rendered Markdown and links. You can skip the Rust build.

For Rust changes, install stable Rust and run this command from the repository root.

```sh
cargo +stable check --locked --workspace --all-targets
```

Builds go to `target/` unless you set a build directory. Copy `.cargo/local.toml.example` to `.cargo/local.toml` to set it and the paths that the KiCad comparison gates use. That file is git-ignored. See [Build and test Kelvin](docs/development.md) for the desktop app, CLI and stock KiCad libraries.

Keep the change focused. Follow the surrounding code and the [repository rules](AGENTS.md#code-rules). When porting KiCad, name the KiCad 10.0.8 source file on the first line and preserve its rounding, ordering and file formats. Check [documented deviations](docs/deviations.md) before changing compatibility behavior.

## Check your work

For a bug fix, reproduce the failure before editing and repeat the same steps afterward. A regression test should fail when you reintroduce the bug. Compare results with a known answer, a file produced by KiCad or a property that holds across inputs.

The Linux CI job runs these engine tests using fixtures in the repository.

```sh
KELVIN_OFFLINE=1 cargo +stable test --locked -p kelvin-engine \
  --test barcode_load_save --test kill_mid_save --test pcb_text_vars \
  --test 'font_*' --test 'text_eval_*' --test 'weird*'
```

For editor changes, read the [design bar](docs/design-bar.md), [capture the changed screen](docs/development.md#capture-a-window-without-opening-it) and try the interaction with a real design. Include before and after images and the input method you used.

For website changes, use Node.js 24 and pnpm 12.28.0.

```sh
cd site
pnpm install --frozen-lockfile
pnpm test
node scripts/measured.mjs --check
pnpm build
```

## Open a pull request

Target `main`. Describe what changed for the user, link any related issue and list the checks you ran, their results and anything you couldn't verify.

[GitHub Actions](.github/workflows/ci.yml) checks the Rust workspace on Linux, macOS and Windows, runs the engine tests above, checks the website’s benchmark data and builds the site. Full KiCad corpus comparisons, GPU rendering and hands-on editor checks run separately. Flag any of those that your change needs.
