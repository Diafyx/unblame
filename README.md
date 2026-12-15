# unblame

Find which change broke your services, and prove it by replaying the failure without that change.

When several updates go out close together and something breaks, most tools guess the cause. unblame tests it:

1. Record the traffic between your services.
2. When something fails, replay that traffic in a safe copy with one change undone.
3. If the failure goes away, that change is the cause. If not, try the next one.

Every part is written in Rust with no outside packages.

## Status

Pre-alpha. There is no usable code or release yet. Work is tracked in the [milestones](https://github.com/Diafyx/unblame/milestones).

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and send a change. Report security issues privately, as [SECURITY.md](SECURITY.md) explains.

## License

unblame is licensed under the [Apache License, Version 2.0](LICENSE).
