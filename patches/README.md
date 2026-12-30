# Maintaining the pinned engine

The root `.upstream-ref` selects a commit from [seedds/nxnative](https://github.com/seedds/nxnative). The Rust CLI in `tools/` applies each file in `series` with `git am -3` and generates the fork indexes. The result lives in a separate ignored Git repository under `engine/`. Keep engine sources out of the fork. Send engine fixes, profiles and upstream documentation changes to nxnative. The queue is for maintainers only.

## Inspect and verify

Run from the root of this fork with the hooks enabled.

```sh
git config core.hooksPath .githooks
./tools/feo status
./tools/feo sync
./tools/feo check
cargo test --locked -p feo-tools
```

`sync` keeps a matching checkout and refuses to replace local work. `sync --force` rebuilds and retains the previous checkout in a sibling folder. The CLI checks a new tree before swapping it into place. A local mirror can be selected with `NX2APPLE_ENGINE_URL`. The installer verifies the committed tree independently. `check` applies the series in a temporary checkout and verifies the generated tree for the reviewed revision.

## Patch policy

Every patch uses `git format-patch` and carries the following commit message fields.

```
Upstream-Status: forwarded seedds/nxnative#475
Reason: Explain the specific reason for carrying this change.
Issue: LNPANDY/NX2Apple#123
```

Use `forwarded` with an upstream PR number, `pending` for a planned submission, `fork-only` for a local choice or declined change, or `backport` with the upstream commit. Remove obsolete patches when updating the pin. Keep changes small and independent. Preserve upstream shader formats, chain and ABI, tool pins and minimum versions. Keep fork settings in `fork_settings.md` and environment classifications in `fork_env_switches.tsv`. Never patch generated indexes, settings, environment tables or the patch listing. The Rust generator produces them from the patched sources during sync.

## Export and update

- `./tools/feo export` converts local engine commits since the last sync to numbered patches. Review every header, change and generated row.
- `./tools/feo candidates --to <sha>` lists relevant upstream changes. `./tools/feo bump --dry --to <sha>` tests the update without changing the queue.
- `./tools/feo bump --to <sha>` updates the pin, queue and links after applying the patches. Resolve any conflicts in the preserved checkout, continue the interrupted Git operation, then apply remaining patches in order and run `./tools/feo refresh <worktree> --to <sha>`.
- `./tools/feo relink` updates links in top-level Markdown files. `./tools/feo tree --out <folder> --zip <archive>` exports a plain engine tree and ZIP.

Run `./tools/feo check` before committing pin or queue changes. Follow the [host integration checks](../native/README.md) for the reviewed tree, adapter hashes and ABI checks. Submit changes on a feature branch. When pushing a stack, every earlier queue must be an unchanged prefix of the final queue. Keep local fixtures, extracted content and private logs out of commits.
