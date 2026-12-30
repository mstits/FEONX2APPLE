# FEONX2APPLE Mac fork

Install hooks first with `git config core.hooksPath .githooks`. Keep them enabled. Never bypass them or push directly to main. Commit only when asked, using the checkout's configured identity. Send changes through a pull request to this fork. Never include game files, keys, personal logs or extracted content.

The Rust launcher lives in src. The Rust game runner, installer and host modules live in runner, installer and native. Run the host, packaging and comparison suites after changes to the engine interfaces. Follow README.md for local checks. Run formatting, Clippy, the Rust tests, packaging and the app smoke test for launcher changes. Run the tools tests when changing engine integration or hooks. Report hardware checks separately from game results. Keep the UI macOS-only.

The pinned nxnative engine is a separate ignored repository. Read its AGENTS.md before working in it. Keep engine sources out of this repository. Engine fixes belong upstream. Preserve the patch queue checks in tools/githooks.py. Run python3 tools/engine.py check for any pin or queue change. Preserve LICENSE and NOTICE.
