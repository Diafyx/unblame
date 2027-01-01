# Changelog

All notable changes to unblame are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and unblame follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, a new minor version may change the command line, the config file and the recording file format.

This file changes only when a release is prepared. Each section becomes the notes of its release on the [releases page](https://github.com/Diafyx/unblame/releases).

## [Unreleased]

## [0.4.0] - 2027-01-01

A connection to a recorder can now carry many requests, and the releases page has a program for ARM64 Linux too.

### Added

- A caller may send many requests on one connection to a recorder (HTTP/1.1 keep-alive). The recorder answers them one after another, in order, and records each one as its own exchange. It closes the connection when the caller asks for it with `connection: close`, speaks HTTP/1.0, sends a request that cannot be read, or sends nothing for the `timeout`. Before, every connection carried one request and then closed (#80).
- The releases page has a program for aarch64 (ARM64) Linux, `unblame-aarch64-linux.tar.gz`. Like the x86_64 one, it carries its own C library, so it runs on any aarch64 Linux. `SHA256SUMS` has a line for each archive, and one build attestation names both (#82).

### Known limits

- Only HTTP/1.1 without TLS. A recorder sends each request to the service over a new connection, and a replay sends each request over a new connection.
- The traffic of a service with `http = no` is not recorded or replayed.
- When a failure needs more than one change undone, unblame names one set where every change is needed, but not always the smallest set. It looks for one only if undoing all the changes together fixes every failed request.
- Calls that do not use the network, such as Unix sockets, are not blocked in a copy.
- A recording holds everything the services send each other, and nothing is hidden. Record only test traffic.
- The programs on the releases page are only for Linux, on x86_64 and aarch64. The tests run in CI only on x86_64.

## [0.3.0] - 2027-01-01

unblame now names causes that need more than one change undone, says when none of the changes is to blame, and gives a report that scripts can read. The program on the releases page runs on any x86_64 Linux.

### Added

- When no single change fixes every failed request, `unblame judge` replays once more with every change undone together, and the report gets a line `all changes together: ...`. This runs only when there is more than one change, every change could be tested and the failure is stable (#73).
- If undoing every change together fixes every failed request, `unblame judge` looks for the changes that must be undone together, and names them: "The cause is a and b together: undoing both fixes every failed request." It exits with 0, as it does when one change is the cause. Each set it tries gets a line in the report (#74).
- If undoing every change together fixes none of the failed requests, the report says that none of the listed changes caused them, for example because the cause is a change of data. The exit code stays 3 (#73).
- `unblame judge --json` prints the report as one JSON object on one line, for scripts. Nothing else goes to the normal output. The lines about the copies stay on the error output, and the exit codes are the same. The user guide describes every field (#75).

### Changed

- The program on the releases page carries its own C library (musl), so it runs on any x86_64 Linux. Before, it needed glibc 2.39 or newer (#72).
- When a recorder cannot pass on a reply, the body of the `502 Bad Gateway` that the caller gets now begins with "unblame could not pass on a reply from the service:" and the reason. Before, it said that the service did not answer, even when the service did answer with a reply that could not be passed on, such as one that was too large (#71).

### Known limits

- Only HTTP/1.1 without TLS. Every connection carries one request and then closes.
- The traffic of a service with `http = no` is not recorded or replayed.
- When a failure needs more than one change undone, unblame names one set where every change is needed, but not always the smallest set. It looks for one only if undoing all the changes together fixes every failed request.
- Calls that do not use the network, such as Unix sockets, are not blocked in a copy.
- A recording holds everything the services send each other, and nothing is hidden. Record only test traffic.
- The program on the releases page is only for x86_64 Linux.

## [0.2.0] - 2026-12-28

unblame now works with more real systems: services that do not speak HTTP, larger messages and slow replies.

### Added

- A service that does not speak HTTP, such as a database or a cache, can be in the config file with `http = no`. unblame starts it in every copy like the other services, but does not record its traffic, so each copy starts it with only what `files` holds. The entry must still speak HTTP (#55).
- `timeout` in the config file sets how many seconds a service may send nothing before the request counts as failed, from 1 to 3600. The default stays 5. When a reply takes too long, the recording, `unblame record` and `unblame judge` say so and name `timeout` (#59).

### Changed

- A request or a reply may now have a body of up to 16 MiB, instead of 1 MiB (#58).
- New recordings use format version 2, which allows the larger bodies. unblame 0.2 reads recordings of version 1 and 2. unblame 0.1 cannot read the recordings of 0.2: it says that only version 1 can be read (#58).
- While it records, the messages under way to and from all your services share 1 GiB of memory. A request that does not fit gets `503 Service Unavailable` and is not in the recording. A reply that does not fit gives the caller `502 Bad Gateway`, and the recording says why. At the end, `unblame record` says how many messages did not fit (#60).
- A reply that is a stream of server-sent events (`text/event-stream`) now fails at once, with a message that says streams are not supported. Before, it failed only at the timeout (#59).
- When a service gives no reply, the `502 Bad Gateway` that the caller gets from a recorder now says why (#59).

### Known limits

- Only HTTP/1.1 without TLS. Every connection carries one request and then closes.
- The traffic of a service with `http = no` is not recorded or replayed.
- A failure that needs two changes together is not named. The report says so.
- Calls that do not use the network, such as Unix sockets, are not blocked in a copy.
- A recording holds everything the services send each other, and nothing is hidden. Record only test traffic.
- The program on the releases page runs on x86_64 Linux with glibc 2.39 or newer, such as Ubuntu 24.04.

## [0.1.1] - 2026-12-28

### Fixed

- unblame no longer stops with a panic, "Broken pipe", when its output goes into a program that stops reading early, such as `unblame check | head -1`. It goes on without printing, stops every service it started, and exits with its usual code (#45).

## [0.1.0] - 2026-12-28

The first release. unblame finds which change broke your own HTTP services on one Linux machine, and proves it by replaying recorded traffic with that change undone.

### Added

- `unblame check` starts every service in your config file once, waits until each one accepts connections, and stops them again (#34).
- `unblame record` starts your services with a recorder in front of each one and saves their traffic in a new file, until you stop it or a command you give ends (#35).
- `unblame judge` replays a recording against fresh copies of your services, with the change to one service undone at a time, and names the change that caused the failures. It exits with 0 when it names a cause and 3 when it finds none (#36).
- The config file lists your services, with an `old` and a `new` start command for each service that changed. [`crates/cli/CONFIG.md`](crates/cli/CONFIG.md) explains it (#34).
- Every replay runs 3 times, or as often as `--replays` says. A change is confirmed or ruled out only when every replay agrees, otherwise the result is "cannot tell" (#33).
- Every copy that `check` and `judge` start runs in a Linux network namespace of its own, so a replay cannot reach a real system. This needs no root rights (#37).
- No service is left running when unblame ends, even after `kill -9` (#34).
- The recording file format, version 1, described in [`crates/record/FORMAT.md`](crates/record/FORMAT.md) (#20, #32).
- A [user guide](docs/guide.md) with an example that you can run. A test runs its commands, so it stays correct (#38).
- A demo: a small shop with a planted bug, recorded and judged by `cargo run -p unblame-demo` (#19, #20, #21, #22).
- The program for x86_64 Linux on the releases page, with a SHA-256 checksum and a signed build attestation.

### Known limits

- Only HTTP/1.1 without TLS. Every connection carries one request and then closes. Chunked messages are read, and passed on with a `content-length` (#32).
- A message body may be at most 1 MiB.
- A service that sends nothing for 5 seconds counts as failed.
- A failure that needs two changes together is not named. The report says so.
- Calls that do not use the network, such as Unix sockets, are not blocked in a copy.
- A recording holds everything the services send each other, and nothing is hidden. Record only test traffic.
- The program on the releases page runs on x86_64 Linux with glibc 2.39 or newer, such as Ubuntu 24.04.

[Unreleased]: https://github.com/Diafyx/unblame/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/Diafyx/unblame/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/Diafyx/unblame/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Diafyx/unblame/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/Diafyx/unblame/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Diafyx/unblame/releases/tag/v0.1.0
