# unblame

Find which change broke your services, and prove it by replaying the failure without that change.

When several updates go out close together and something breaks, most tools guess the cause. unblame tests it:

1. Record the traffic between your services while the failure happens.
2. Replay that traffic in fresh copies of your services, with one change undone at a time.
3. If the failure goes away, that change is the cause. If not, try the next one.

Every part is written in Rust with no outside packages.

## How to use it

List your services in a config file, with the commands that start the old and the new version of each one. Then check that they start, record the failure, and let unblame find the cause. With the example of the [user guide](docs/guide.md):

<!-- from the guide -->
```sh
cd docs/example
unblame check
unblame record orders.unblame -- python3 send-orders.py
unblame judge orders.unblame
```

`unblame judge` ends with the result:

<!-- from the guide -->
```text
Undoing the change to one service at a time
2 of 5 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  prices: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
The cause is prices.
```

Every replay runs three times, each time against a fresh copy. If the copy does not fail like the recording, or the replays do not agree, the result is "cannot tell" instead of a guess. The copies run in a network of their own, so a replay cannot reach a real system, such as a real payment provider.

The [user guide](docs/guide.md) explains how to build unblame, every command and result, and the limits. [CONFIG.md](crates/cli/CONFIG.md) has every rule of the config file.

## Download

The [releases page](https://github.com/Diafyx/unblame/releases) has the `unblame` program for Linux on two kinds of processor: `unblame-x86_64-linux.tar.gz` for 64-bit Intel and AMD, and `unblame-aarch64-linux.tar.gz` for 64-bit ARM (ARM64). It carries its own C library, so it does not depend on the one of the system. It needs no Rust. To download the latest release for your processor, check it and run it:

```sh
arch="$(uname -m)"
curl -LO "https://github.com/Diafyx/unblame/releases/latest/download/unblame-$arch-linux.tar.gz"
curl -LO https://github.com/Diafyx/unblame/releases/latest/download/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf "unblame-$arch-linux.tar.gz"
"./unblame-$arch-linux/unblame" --help
```

`uname -m` prints `x86_64` or `aarch64`, the name in the archive. `SHA256SUMS` has a line for each archive, and `--ignore-missing` skips the one you did not download. With the [GitHub CLI](https://cli.github.com), `gh attestation verify "unblame-$arch-linux.tar.gz" --repo Diafyx/unblame` also shows that the release workflow of this repository built the archive. Every change is listed in the [changelog](CHANGELOG.md).

## Status

Version 0.4 finds the cause of a failure in your own HTTP services on one Linux machine. It is early work: expect changes. What it cannot do yet:

- It needs Linux, and a system that lets normal users make user namespaces.
- It reads plain HTTP only, not HTTPS, and only between the services in the config file. A service that does not speak HTTP, such as a database, can run with `http = no`, but its traffic is not recorded.
- A service that sends nothing for 5 seconds counts as failed, unless `timeout` in the config file gives it longer. Streams, such as server-sent events, are not supported.
- When the failure needs more than one change undone, it names one set where every change is needed, but not always the smallest set.
- A recording holds everything the services send, and nothing is hidden yet. Record test traffic, not real customers.

Work is tracked in the [milestones](https://github.com/Diafyx/unblame/milestones).

## The demo

The repository also has a demo that shows the whole idea on a small shop in one command. Three updates go out at the same time, and one of them breaks the large orders. It records the failure, then replays it with one update undone at a time:

```sh
cargo run -p unblame-demo
```

It ends with the result:

```text
Undoing one update at a time
2 of 6 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  shop v2: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  stock v2: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  payment v2: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
The cause is payment v2.
```

The steps also run one by one. This keeps the recording, in the [recording file format](crates/record/FORMAT.md), finds the cause in it, and shows every order with payment back on its old version:

```sh
cargo run -p unblame-demo -- record shop.unblame
cargo run -p unblame-demo -- judge shop.unblame
cargo run -p unblame-demo -- replay shop.unblame payment=v1
```

The same shop works with the `unblame` command too. [`crates/cli/demo.conf`](crates/cli/demo.conf) is its config file.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and send a change. Report security issues privately, as [SECURITY.md](SECURITY.md) explains.

## License

unblame is licensed under the [Apache License, Version 2.0](LICENSE).
