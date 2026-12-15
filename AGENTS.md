# Notes for coding agents

Read [CONTRIBUTING.md](CONTRIBUTING.md) first. Its rules apply to agents too, and CI checks them.

- Build and test only with `cargo xtask`. Run `cargo xtask check` before you finish.
- Keep each change to one issue. Do not edit files the issue does not need.
- Never add an outside package. Not from crates.io, not from Git. Write the code in this repository instead.
- Do not change CI or the recording file format unless the issue asks for it.
- Do not weaken a check to make it pass: no `#[allow]` or skipped test without a comment that says why.
- A new tracked file must match a group in `.github/filters.yml`.
- Pull request titles are `type(scope): summary`, and the description keeps every template heading.
- Never commit secrets, tokens, personal data or real recorded traffic.
