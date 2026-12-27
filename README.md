# unblame

Find which change broke your services, and prove it by replaying the failure without that change.

When several updates go out close together and something breaks, most tools guess the cause. unblame tests it:

1. Record the traffic between your services.
2. When something fails, replay that traffic in a safe copy with one change undone.
3. If the failure goes away, that change is the cause. If not, try the next one.

Every part is written in Rust with no outside packages.

## Status

Pre-alpha. There is no release yet, and unblame cannot test your own services yet. Work is tracked in the [milestones](https://github.com/Diafyx/unblame/milestones).

What runs today is the whole idea on a small shop. Three updates go out at the same time, and one of them breaks the large orders. This command records the failure, then replays it with one update undone at a time:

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

Every replay runs three times, each time against a fresh copy. If the replays with nothing undone do not match the recording, or the replays of a change do not agree, the result is "cannot tell" instead of a guess.

The steps also run one by one. This keeps the recording, in the [recording file format](crates/record/FORMAT.md), finds the cause in it, and shows every order with payment back on its old version:

```sh
cargo run -p unblame-demo -- record shop.unblame
cargo run -p unblame-demo -- judge shop.unblame
cargo run -p unblame-demo -- replay shop.unblame payment=v1
```

A recording holds everything the services send each other, and nothing is hidden yet. Do not record real traffic.

The `unblame` command for your own services is on its way. Today it reads a [config file](crates/cli/CONFIG.md) that lists your services, and `unblame check` shows that each one starts and stops:

```sh
cargo build -p unblame -p unblame-demo
PATH="$PWD/target/debug:$PATH" unblame check --config crates/cli/demo.conf
```

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and send a change. Report security issues privately, as [SECURITY.md](SECURITY.md) explains.

## License

unblame is licensed under the [Apache License, Version 2.0](LICENSE).
