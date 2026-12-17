# unblame

Find which change broke your services, and prove it by replaying the failure without that change.

When several updates go out close together and something breaks, most tools guess the cause. unblame tests it:

1. Record the traffic between your services.
2. When something fails, replay that traffic in a safe copy with one change undone.
3. If the failure goes away, that change is the cause. If not, try the next one.

Every part is written in Rust with no outside packages.

## Status

Pre-alpha. There is no release yet, and unblame cannot find a cause yet. Work is tracked in the [milestones](https://github.com/Diafyx/unblame/milestones).

What runs today is the small shop that unblame will be tested on. This command sends the same orders to it before and after three updates, and one of the updates breaks the large orders:

```sh
cargo run -p unblame-demo
```

It can also record the traffic between the services, in the [recording file format](crates/record/FORMAT.md):

```sh
cargo run -p unblame-demo -- record shop.unblame
```

Then it can send the recorded orders to fresh copies of the services. This runs payment on its old version, and the failed orders work again:

```sh
cargo run -p unblame-demo -- replay shop.unblame payment=v1
```

A recording holds everything the services send each other, and nothing is hidden yet. Do not record real traffic.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and send a change. Report security issues privately, as [SECURITY.md](SECURITY.md) explains.

## License

unblame is licensed under the [Apache License, Version 2.0](LICENSE).
