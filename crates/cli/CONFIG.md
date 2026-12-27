# The unblame config file

The config file tells unblame which services make up your system, how to start each one, and which one your customers call. unblame reads `unblame.conf` in the current folder, or the file you name with `--config`.

Run `unblame check` after every change to the file. It starts every service once, waits until each one accepts connections, and stops them again.

## An example

```text
# Customers call the shop.
entry = shop

[stock]
old = ./stock-v1 --port {port}
new = ./stock-v2 --port {port}

[shop]
new = ./shop --port {port} --stock {stock} --data {dir}
```

The shop calls stock, so unblame starts stock first and puts its address where the shop's command says `{stock}`. Stock has an old and a new command, so the update of stock is a change that unblame can test. The shop has only a new command, so it always runs as it does now.

[`demo.conf`](demo.conf) describes the demo shop in this repository.

## The rules

- Each line is a setting like `name = value`, a service like `[stock]`, a comment that starts with `#`, or empty.
- The settings at the top, before the first service, are about the whole system:

  | Setting | What it means |
  | --- | --- |
  | `entry` | The service your customers call. Required. |
  | `wait` | How many seconds a service may take to accept connections, from 1 to 3600. The default is 30. |

- Each service has these settings:

  | Setting | What it means |
  | --- | --- |
  | `new` | The command that starts the version that runs now. Required. |
  | `old` | The command that starts the version from before the change. Only a service with an `old` command is a change that unblame tests. |
  | `address` | Leave it out, and unblame picks a port and gives it to the service as `{port}`. Write `address = printed` for a service that picks its own port and prints its address, like `127.0.0.1:4000`, as the first line of its output. |
  | `files` | A folder to copy into the service's own folder before it starts, so that it starts from a saved state. The path is from the folder of the config file. |

- A service name has small letters, digits, `-` and `_`, and starts with a letter. `port`, `dir` and `here` cannot be names.
- Each setting appears once. Every mistake is an error that gives the line and says what to do.

## Commands

A command is a program and its arguments, split at spaces. Quotes, `'like this'` or `"like this"`, keep spaces in an argument. There is no other escaping, and no shell: to use one, write `sh -c '...'`.

unblame fills in these placeholders:

| Placeholder | Becomes |
| --- | --- |
| `{port}` | The port the service must listen on, at 127.0.0.1 or at all addresses. |
| `{dir}` | The folder of the service's own. It is empty, or holds a copy of `files`. |
| `{here}` | The folder of the config file. |
| `{stock}` | The address of the service named `stock`, like `127.0.0.1:20437`. Any service name works. |

Other text in braces, like `${HOME}`, stays as it is.

The program is found like this:

- A name without a `/`, like `java`, is looked for on the `PATH`.
- A path that does not start with `/`, like `./stock-v2`, is taken from the folder of the config file.

## Every copy is separate

unblame starts the services many times: once as they run now, and once for each change it tests. Every time is a fresh copy:

- **Its own ports.** unblame picks free ports from 10000 up to the ports the system uses for outgoing connections. Another program could still take a port between the moment unblame picks it and the moment the service starts listening. Then the service fails to start, and the check says so.
- **Its own folder.** Each service runs in an empty folder of its own, which is also `{dir}`. Paths in arguments, like `--data ./data`, start there. unblame removes the folder when it stops the copy.
- **Nothing left behind.** Each service runs in a process group of its own. To stop it, unblame closes its standard input, asks the whole group to stop, waits 5 seconds, and then kills what is left. A small helper process does the same if unblame itself is stopped, by Ctrl-C or even by `kill -9`.

What is not separate yet: a service in a copy can still reach other programs and machines, for example a real payment provider. Do not use unblame with services that can do harm that way.
