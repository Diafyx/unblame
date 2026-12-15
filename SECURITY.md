# Security policy

## Supported versions

unblame has no release yet. Until 0.1.0 is out, fixes go to the `main` branch only.

After that, only the latest release gets security fixes. A fix ships as a new patch release, for example 0.1.1 after 0.1.0. Older releases do not get fixes, so please upgrade.

| Version              | Supported |
| -------------------- | --------- |
| Latest 0.x release   | Yes       |
| Older releases       | No        |

## Reporting a vulnerability

Please do not report security issues in public issues, pull requests or discussions.

Report them privately through GitHub: <https://github.com/Diafyx/unblame/security/advisories/new>. Only the maintainers can see the report.

Please include:

- What the issue is and what an attacker could do with it.
- The unblame version or commit, your OS and Rust version.
- Steps or code that show the issue.

Do not send real recorded traffic. It can hold passwords, tokens or personal data. Make a small example instead.

## What happens next

- We aim to reply within 7 days to confirm we got the report.
- We work on a fix in a private advisory and keep you updated there.
- When the fix is released, we publish the advisory. We credit you unless you ask us not to.

## What counts

unblame records the traffic between services and replays it. These are in scope:

- A replay that reaches a real service or outside system, instead of the safe copy.
- Recorded secrets, such as passwords or tokens, that end up somewhere they should not, such as a report or a log.
- A crafted recording file or network message that makes unblame crash, hang, use too much memory, or run code.
- Memory safety bugs, such as a crash in `unsafe` code.

Our own TLS code, when it arrives, is for learning and testing only, and is not meant to protect real traffic. A weakness in it is still worth reporting.
