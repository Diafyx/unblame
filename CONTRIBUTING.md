# Contributing to unblame

Thank you for helping. This guide explains how work moves from an issue to a merged pull request, and every rule that CI checks on the way.

By taking part, you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). To report a security issue, see [SECURITY.md](SECURITY.md). Do not open a public issue for it.

## Principles

- **We build every part ourselves.** unblame uses no outside packages: no crates from crates.io, no Git dependencies. Only Rust and its standard library. Over time we replace parts of the standard library with our own code too. If you need something a package would give you, we write it in this repository.
- **Prove, do not guess.** unblame names a cause only when a replay confirms it. Code and docs follow the same idea: a claim needs a test.
- **Small pull requests.** One issue, one branch, one pull request. Small changes are easier to review and to revert.
- **Local checks match CI.** CI runs the same `cargo xtask` commands you run locally, so a green local run should mean a green CI run.
- **Rules live in code.** Every rule below is checked by a tool in this repository. If the guide and the tool disagree, the tool is right and the guide has a bug. Please report it.

## Setup

You need:

- [rustup](https://rustup.rs). The `rust-toolchain.toml` file picks the stable toolchain with clippy and rustfmt, so you do not pick a version yourself. If rustup does not install it the first time you run cargo, run `rustup toolchain install` in the repository.
- Linux. unblame is built for Linux first. Windows comes later. On Windows, use WSL 2.
- A system that lets normal users make user namespaces. The tests start copies of services in a network of their own. `unshare --user --net true` prints nothing if it works. The [user guide](docs/guide.md#limits) says what to do if not.
- python3. A test runs the example of the user guide, whose services are Python programs. Most Linux systems have it.

Optional:

- [uv](https://docs.astral.sh/uv/getting-started/installation/), for the lint tools: typos, actionlint and zizmor. uv installs the versions pinned in `uv.lock` by itself. These tools only check the repository. Nothing we build or ship uses them.
- The oldest supported Rust, to run `cargo xtask msrv`: `rustup toolchain install 1.100 --profile minimal`.

If uv is missing, `cargo xtask` skips its steps and says so. CI always runs them.

## Building and testing

`cargo xtask` is the only build tool. Run `cargo xtask help` to list the commands. The main ones:

| Command | What it does |
| --- | --- |
| `cargo xtask check` | Every check below, in order. Run it before you push. |
| `cargo xtask fmt` | Checks formatting. Fix it with `cargo fmt --all`. |
| `cargo xtask lint` | Clippy on all targets and features, warnings are errors. |
| `cargo xtask test` | The tests. |
| `cargo xtask doc` | Builds the docs, warnings are errors. |
| `cargo xtask deps` | Fails if `Cargo.lock` lists any outside package. |
| `cargo xtask filters` | Every tracked file matches a group in `.github/filters.yml`. |
| `cargo xtask typos` | Spelling. |
| `cargo xtask workflows` | GitHub workflows (actionlint and zizmor). |
| `cargo xtask msrv` | The tests with the oldest supported Rust. Not part of `check`. |
| `cargo xtask pr-size` | The size label your branch will get. Not part of `check`. |

All commands use `--locked`, so `Cargo.lock` must be up to date. Commit it in the same pull request when it changes.

The workspace turns on strict lints in `Cargo.toml`: `unsafe_code` is denied everywhere but in one module, `crates/netns/src/sys.rs`, where every unsafe block says why it is correct. Missing docs and Clippy's pedantic lints warn, and `cargo xtask lint` turns warnings into errors.

### Supported versions

- Rust: edition 2024, oldest supported version 1.100 (`rust-version` in `Cargo.toml`).
- OS: Linux. Windows is planned.

### Testing standard

- Every change in behaviour comes with tests.
- A bug fix includes a test that fails without the fix.
- Tests must be deterministic. A test that fails at random gets the `flaky` label and is fixed or removed, not ignored.

## Issues

Every change starts with an issue, so the work is agreed on before anyone writes code.

- Search the open issues first.
- Use a form: bug report, feature request or task. Questions go to [Discussions](https://github.com/Diafyx/unblame/discussions).
- For a large change, wait for a maintainer to agree on the approach before you start.
- A maintainer sets the labels, the milestone and, for a large piece of work, a parent umbrella issue. New issues get `status/triage` until then.

## Branches

Name your branch `<type>/<issue>-<slug>`:

- `<type>` is a commit type from the table below, and must match the type in the pull request title.
- `<issue>` is the issue number, and the pull request must link that issue.
- `<slug>` is a few lowercase words or digits joined with `-`.

For example: `feat/10-record-traffic`, `fix/41-replay-timeout`.

## Commits

Every commit must be:

- **Signed** with an SSH or GPG key, so GitHub shows it as "Verified". `main` accepts only signed commits. See [GitHub's guide to commit signing](https://docs.github.com/en/authentication/managing-commit-signature-verification/signing-commits).
- **Signed off.** Add a `Signed-off-by:` line with `git commit -s`. It means you certify the [Developer Certificate of Origin](https://developercertificate.org): you have the right to submit the change under the project's license. The name and email in the line must be your real ones. Maintainers check this during review.

Write commit messages in the [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) style. Pull requests are squash-merged, so the pull request title becomes the commit on `main`. The title is what matters most.

## Pull requests

Nothing goes straight to `main`. Every change is a pull request, and `main` needs two checks to pass: `ci-gate` and `pr-hygiene`.

The `pr-hygiene` check reads your pull request and lists every rule it breaks, with what to do about it. It runs again whenever you push, or edit the title, the description, the labels or the milestone.

### Title

The title must be `type(scope): summary`:

- `type` is one of the types below.
- `scope` is one of the areas below, or `deps` for a dependency update. The scope is required.
- Add `!` before the colon for a breaking change, for example `feat(record)!: change the file header`.
- The summary does not end with a full stop.

| Type | Use it for | Label |
| --- | --- | --- |
| `feat` | A new capability | `type/feature` |
| `fix` | A bug fix | `type/bug` or `type/security` |
| `perf` | A performance improvement | `type/perf` |
| `refactor` | A code change that neither fixes a bug nor adds a feature | `type/refactor` |
| `test` | Tests only | `type/test` |
| `docs` | Documentation | `type/docs` |
| `ci` | CI, workflows and repository automation | `type/ci` |
| `build` | Build system or toolchain | `type/build` |
| `chore` | Maintenance with no code change | `type/chore` |
| `revert` | Reverting an earlier change | the label of what it reverts |

### Description

- Link the issue with a closing keyword, for example `Closes #10`. The issue must be open, and it must be the issue in your branch name. Links inside code or HTML comments do not count, as on GitHub.
- Keep every heading of the pull request template. Write "N/A" under a heading that does not apply.

### Labels and milestone

- Exactly one `type/*` label, matching the title type as in the table above.
- At least one `area/*` label, including the one for the title scope (a `deps` scope needs no matching label).
- The same milestone as the linked issue.

Maintainers set labels and milestones, so a first-time contributor can leave them to us.

### Size

The `pr-size` job counts added plus deleted lines and sets one `size/*` label for you. Files marked `linguist-generated` in `.gitattributes`, such as `Cargo.lock` and `uv.lock`, do not count.

| Label | Changed lines |
| --- | --- |
| `size/S` | up to 100 |
| `size/M` | 101 to 300 |
| `size/L` | 301 to 700 |
| `size/XL` | 701 to 1500 |
| `size/XXL` | more than 1500 |

A `size/XXL` pull request fails unless its "Why is this PR large?" section explains why. Split the change if you can.

### Bots

Dependabot pull requests skip the branch, issue and template rules. Their titles and labels are still checked. Dependabot is not turned on yet. When it is, it will only update the pinned GitHub actions and lint tools, because unblame has no packages to update.

## CI

`ci-gate` passes when every CI job that should run has passed.

To save time, CI picks jobs from the files you changed (see `.github/filters.yml`):

- A change to Rust code in `crates/` or `demo/`, or to the user guide in `docs/`, runs the tests with stable Rust and with the oldest supported version. A test runs the guide's example, so the guide counts as code.
- A change to the workflows or the build files runs every job.
- The `lint` job always runs. The `pr-size` job runs on every pull request.

Every tracked file must match a group in `.github/filters.yml`. If you add a file that matches none, `cargo xtask filters` fails and tells you which file. Add it to the right group.

Add the `ci:full` label to run every job whatever you changed. CI also runs every job after each merge and every Monday.

Every action in a workflow is pinned to a full commit SHA, and each job gets only the permissions it needs. `cargo xtask workflows` checks both.

CodeQL looks for security bugs in the Rust code. It uses GitHub's default setup, so it has no workflow file, and it puts what it finds in the repository's Security tab.

## Labels

All labels are defined in `.github/labels.yml` and synced to GitHub when that file changes on `main`. A label that is not in the file is deleted, so add new labels there.

| Group | Labels | Meaning |
| --- | --- | --- |
| Type | `type/*` | Kind of change. One per issue and pull request. |
| Area | `area/*` | Part of the project. Also the allowed title scopes. |
| Size | `size/*` | An estimate on issues, the real count on pull requests. |
| Priority | `priority/P0`, `P1`, `P2` | Drop everything, this milestone, nice to have. |
| Status | `status/*` | Triage, blocked, or needs a maintainer decision. |
| Other | `ci:full`, `flaky`, `breaking-change`, `good first issue`, ... | See the label descriptions on GitHub. |

The areas are: `core`, `http`, `record`, `replay`, `judge`, `cli`, `netns`, `demo`, `ci`, `docs` and `release`.

## Milestones

Work is grouped into [milestones](https://github.com/Diafyx/unblame/milestones), done in order:

1. **bootstrap**: the repository rules, CI and tooling.
2. **demo**: one command breaks a small shop, records the failure, replays it and names the change that caused it.
3. **v0.1.0**: the first release. unblame finds the cause of a failure in your own HTTP services on one Linux machine.
4. **v0.1.1**: a fix for output that is closed early.
5. **v0.2.0**: work with more real services: services that do not speak HTTP, bodies up to 16 MiB, a `timeout` setting for slow services, and a cap on the memory that recording takes.
6. **v0.3.0**: name causes that need more than one change undone, say when none of the changes is to blame, give a report that scripts can read, and run on any x86_64 Linux.
7. **v0.4.0**: keep a connection open for more than one request, and run on ARM64 Linux too.

Large pieces of work have an umbrella issue (label `umbrella`) with sub-issues.

## Releases

The version lives in one place, `[workspace.package]` in `Cargo.toml`, and every crate uses it. unblame follows [Semantic Versioning](https://semver.org). Before 1.0, a release with a new feature or a breaking change raises the minor version (0.1.0 to 0.2.0), and a release with only fixes raises the patch version (0.1.0 to 0.1.1).

A release is the program for Linux on x86_64 and on aarch64 (ARM64), built by the [release workflow](.github/workflows/release.yml) and published on the [releases page](https://github.com/Diafyx/unblame/releases). Only a maintainer can publish one:

1. Merge every issue in the version's milestone.
2. Merge a pull request that sets the version in `Cargo.toml` and `Cargo.lock`, and adds its section to [`CHANGELOG.md`](CHANGELOG.md) with the day of the release. That section becomes the release notes.
3. Check that CI is green on that commit of `main`. To try the release build there, run the Release workflow by hand from the Actions tab. A manual run builds everything and publishes nothing.
4. Tag that commit with a signed tag, `v` plus the exact version, and push the tag:

   ```sh
   git switch main
   git pull --ff-only
   git tag -s v0.1.0 -m "v0.1.0"
   git push origin v0.1.0
   ```

5. The workflow checks that the tag matches the version in `Cargo.toml`, and stops if not. It builds an archive for each processor, on a runner with that processor, and one `SHA256SUMS` file for both, then waits. A maintainer approves the `release` environment in the run, and the workflow publishes the release with a signed build attestation.
6. Download both archives and check the checksums and the attestation. Run the guide's example with the x86_64 program on a clean Ubuntu 24.04 machine. The build already ran the aarch64 program on the ARM runner, to check that it prints its version. Then close the milestone.

Never move or reuse a published tag. A fix is a new patch release.

`cargo xtask dist` builds the same files for one processor, in `target/dist`, and runs on Linux on that processor, because it runs the program to check it. It builds the x86_64 program, or the aarch64 one with `RELEASE_ARCH=aarch64` set. It uses the Rust target `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`, so that the program runs on any Linux on its processor. Add the target once, for example with `rustup target add x86_64-unknown-linux-musl`. With `RELEASE_TAG=v0.1.0` set, it checks the tag first, as the workflow does.
