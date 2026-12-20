# session-context-jay — Thread
Status: OPEN
Ball: Pulse Hook (jay)
Topic: session-context-jay
Created: 2026-12-20T14:10:49.045529+00:00

---
Entry: Pulse Hook (jay) 2026-12-20T14:10:49.045529+00:00
Index: 0
Role: scribe
Type: Note
Title: Session: cargo-local-config, kicad-cli-portability, erc-oracle-gates

{
  "record_kind": "extracted_theme",
  "theme_status": "extracted",
  "author_id": "jay",
  "repo_id": "kelvin",
  "branch": "main",
  "session_id": "9e14bd3f-4f72-451c-b570-6ec73ea512ce",
  "captured_at": "2026-12-20T14:10:44.387154+00:00",
  "summary_hash": "sha256t16:6ff5e934d650532b",
  "technical_focus": [
    "cargo-local-config",
    "kicad-cli-portability",
    "erc-oracle-gates",
    "fork-pr-workflow",
    "linux-macos-setup"
  ],
  "session_intent": "Generalize the Kelvin Rust port's build and test setup from Windows-only to Linux and macOS, land the changes on a fork via PR, and determine what remains to fully prepare the machine for testing.",
  "observations": [
    {
      "kind": "decision",
      "text": "Replaced hardcoded Windows paths in .cargo/config.toml with an optional git-ignored .cargo/local.toml plus a checked-in local.toml.example, keeping only portable env vars and aliases in the tracked config."
    },
    {
      "kind": "insight",
      "text": "Cargo's build.target-dir does not set CARGO_TARGET_DIR, so local.toml must set both, and [env] values do not override already-set environment variables unless force = true."
    },
    {
      "kind": "procedure",
      "text": "ERC oracle regeneration workflow: copy stock sym/fp lib tables into the private KELVIN_KICAD_CONFIG, delete stale oracle/erc and erc-work output, then run cargo xtask oracle erc and erc-compare."
    },
    {
      "kind": "problem",
      "text": "The first ERC oracle run produced 338 differing files because the private kicad-config lacked library tables, causing over 4,000 'configuration does not include the symbol library' messages."
    },
    {
      "kind": "resolved_loop",
      "text": "After installing the stock library tables and regenerating, ERC differences dropped from 338 to 50 (12 pointer order, 1 known, 2 refused)."
    },
    {
      "kind": "insight",
      "text": "Most remaining ERC differences trace to upstream's run_kicad_check in xtask/src/main.rs copying only top-level project files, so project-local libraries in subfolders are missing for KiCad."
    },
    {
      "kind": "lesson",
      "text": "codex review --base cannot be combined with a custom prompt, so the PR review was run via codex exec with a read-only sandbox and gpt-6.2-sol at medium effort."
    },
    {
      "kind": "problem",
      "text": "The Codex review raised 7 findings; three real ones (KELVIN_KICAD_CONFIG panic on fresh checkout, panic when kicad-cli is absent, macOS symlink resolving to the wrong install root) were fixed in commit 2c7f9867b and four were dismissed."
    },
    {
      "kind": "pr_merged",
      "text": "PR https://github.com/mostlyharmless-ai/kelvin/pull/1 was merged as merge commit ce432d5c3, with all 5 GitHub CI jobs passing on ubuntu-24.04, macos-15 and windows-2025."
    },
    {
      "kind": "decision",
      "text": "Set the mostlyharmless-ai fork as origin and hridaya423/kelvin as upstream, with PRs targeting the fork."
    },
    {
      "kind": "decision",
      "text": "Used a shallow clone of KiCad tag 10.0.8 (1.4 GB) symlinked at ~/kelvin-data/ref/kicad instead of a full clone."
    },
    {
      "kind": "insight",
      "text": "The user's ~/.config/kicad/10.0 settings files were verified unchanged across both ERC runs, confirming the private KELVIN_KICAD_CONFIG isolation works."
    },
    {
      "kind": "opened_loops",
      "text": "Remaining machine preparation items were identified: generate the DRC oracle, install kipy and plugin venvs with network access, fetch 5 plugin fixture zips, and recreate missing plot/sym/text-vars oracle generator scripts that only existed on upstream's Windows PC."
    },
    {
      "kind": "opened_loops",
      "text": "Decisions remain open on whether to fix run_kicad_check's top-level-only copy behaviour, whether to port the Windows-only bench tools, and whether to commit any gate code fixes."
    }
  ],
  "confidence": 0.93,
  "extractor_version": "pulse-extractor-v1"
}

<!-- Entry-ID: 01MA9WMXJGEFB024Y9QYACFDKT -->

---
Entry: Pulse Hook (jay) 2026-12-20T18:17:54.474824+00:00
Index: 1
Role: scribe
Type: Note
Title: Session: kelvin-test-gates, kicad-cli-oracle, kipy-venv-setup

{
  "record_kind": "extracted_theme",
  "theme_status": "extracted",
  "author_id": "jay",
  "repo_id": "kelvin",
  "branch": "main",
  "session_id": "9e14bd3f-4f72-451c-b570-6ec73ea512ce",
  "captured_at": "2026-12-20T18:17:50.367227+00:00",
  "summary_hash": "sha256t16:cb9044eef42cb462",
  "technical_focus": [
    "kelvin-test-gates",
    "kicad-cli-oracle",
    "kipy-venv-setup",
    "linux-macos-portability",
    "app-build-and-run"
  ],
  "session_intent": "Prepare the Kelvin Rust port for testing on Linux by running and fixing the oracle/comparison gates, then build and launch the app.",
  "observations": [
    {
      "kind": "pr_merged",
      "text": "PR #1 (ce432d5c3) merged, making the development setup portable to Linux and macOS."
    },
    {
      "kind": "pr_merged",
      "text": "PR #2 (ee288ec03) merged with 5/5 CI jobs passing, covering the gate fixes, stock table install, kipy venv hashes and docs."
    },
    {
      "kind": "problem",
      "text": "kipy gate failed three ways: broken board_jobs_pb2 import, get_kicad_binary_path returning /usr/bin/pcbnew on Linux, and missing GetEmbeddedFiles in kicad-python 0.8.0."
    },
    {
      "kind": "problem",
      "text": "pcbnew-compare is blocked because the distro KiCad oracle aborts on _GLIBCXX_ASSERTIONS UB probes and Kelvin's live project lock refuses the second LoadBoard."
    },
    {
      "kind": "insight",
      "text": "A plain recursive copy of the KiCad reference would move ~44 GB, so referenced_subdirectories was used to copy only the subfolders actually referenced by each project."
    },
    {
      "kind": "insight",
      "text": "Installing stock KiCad library tables lazily inside kicad_cli::command() behind a Once avoids printing warnings on every xtask command in CI."
    },
    {
      "kind": "decision",
      "text": "Stopped chasing the pcbnew-compare oracle aborts after the second UB probe, per the user's instruction to avoid corner cases and diminishing returns."
    },
    {
      "kind": "decision",
      "text": "Dismissed the Codex review finding about symlink loops in copy_dir, since the code predates the change and the corpus has none."
    },
    {
      "kind": "procedure",
      "text": "Gate workflow: run oracle erc/drc, then erc-compare and drc-compare, kipy, and the code checks, with kicad-cli always invoked through crate::kicad_cli::command() and a private KICAD_CONFIG_HOME."
    },
    {
      "kind": "lesson",
      "text": "The kipy venv needs one run with KELVIN_OFFLINE=0 to install hash-pinned wheels, and wxPython has no Linux wheel so kipy-wx cannot run here."
    },
    {
      "kind": "lesson",
      "text": "kelvin_binary() requires kelvin to be built with the same profile as xtask, e.g. cargo build -j 4 -p kelvin-cli -p xtask."
    },
    {
      "kind": "opened_loops",
      "text": "Kelvin's live project lock regression (claim.rs) blocks pcbnew-compare and --plugins and was reported but not fixed."
    },
    {
      "kind": "opened_loops",
      "text": "Remaining erc-compare and drc-compare differences are all Kelvin logic issues (unit net ordering, sub-sheet pin_not_connected, item attachment, clearance/shorting counts) left for future work."
    },
    {
      "kind": "opened_loops",
      "text": "The live kelvin-app window (PID 1127298) is running on the desktop and awaits the user's decision to drive or close it."
    }
  ],
  "confidence": 0.9,
  "extractor_version": "pulse-extractor-v1"
}

<!-- Entry-ID: 01MAAASBH7GS0H1JPX63DX16PV -->
