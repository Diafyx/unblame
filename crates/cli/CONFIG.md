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
  | `timeout` | How many seconds a service may send nothing while it answers, before the request counts as failed, from 1 to 3600. The default is 5. Raise it for services with slow replies, such as reports. |

- Each service has these settings:

  | Setting | What it means |
  | --- | --- |
  | `new` | The command that starts the version that runs now. Required. |
  | `old` | The command that starts the version from before the change. Only a service with an `old` command is a change that unblame tests. |
  | `address` | Leave it out, and unblame picks a port and gives it to the service as `{port}`. Write `address = printed` for a service that picks its own port and prints its address, like `127.0.0.1:4000`, as the first line of its output. |
  | `files` | A folder to copy into the service's own folder before it starts, so that it starts from a saved state. The path is from the folder of the config file. |
  | `http` | Write `http = no` for a service that does not speak HTTP, such as a database or a cache. See [below](#services-that-do-not-speak-http). |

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

## Services that do not speak HTTP

A database, a cache or a message queue speaks a protocol of its own. List it like any other service, with `http = no`:

```ini
[db]
new = redis-server --port {port} --dir {dir}
files = saved-db
http = no

[shop]
new = ./shop --port {port} --db {db}
```

- `unblame check` and `unblame judge` start it in every copy, like any other service. It is ready when it accepts connections.
- `unblame record` puts no recorder in front of it. The other services get its own address, so they call it directly, and none of its traffic is in the recording.
- Each copy starts it fresh, in an empty folder of its own, with only what `files` holds. It does not get the data that the real one had while you recorded. Save the data it needs to start in the state of the recording, and give it with `files`.
- It can have an `old` command too, so a change to it can be tested.
- The entry cannot have `http = no`, because unblame records the requests that customers send to the entry, and sends them again.

## Every copy is separate

unblame starts the services many times: once as they run now, and once for each change it tests. Every time is a fresh copy:

- **Its own network.** The services of a copy share a network of their own, so they reach each other and nothing else. `unblame record` is the one exception. See [below](#no-calls-to-other-machines).
- **Its own ports.** unblame picks free ports from 10000 up to the ports the system uses for outgoing connections. In a copy's own network, no other program can take them. When recording, another program could still take a port between the moment unblame picks it and the moment the service starts listening. Then the service fails to start, and unblame says so.
- **Its own folder.** Each service runs in an empty folder of its own, which is also `{dir}`. Paths in arguments, like `--data ./data`, start there. unblame removes the folder when it stops the copy.
- **Nothing left behind.** Each service runs in a process group of its own. To stop it, unblame closes its standard input, asks the whole group to stop, waits 5 seconds, and then kills what is left. A small helper process does the same if unblame itself is stopped, by Ctrl-C or even by `kill -9`.

## No calls to other machines

A copy must never reach a real system, such as a real payment provider. So unblame runs every copy that `unblame check` and `unblame judge` start in a Linux network namespace of its own. It has only the loopback interface, with the addresses `127.0.0.1` and `::1`:

- The services of one copy reach each other there, at the addresses that unblame puts in their commands.
- A call to another machine, or to another program on this machine, fails at once, as if there were no network. Nothing leaves the copy.
- unblame reaches the services through a small helper process, which makes the namespace and passes unblame's connections in. The address that `unblame check` prints for a service is the way in from outside, not the address the service listens on.
- The services keep your user id and get no extra rights. unblame needs no root rights for this.

`unblame record` is different: it runs your services as they really run, on the network of this machine, because it records real traffic. Its recorders run in unblame, outside any namespace.

What the namespace does not stop:

- Calls that do not use the network, such as a Unix socket in a folder the service can open, like the socket of a local database. Do not give a copy access to sockets of real systems.
- Files. A service can still read and write every file that you can.

A service that needs another machine to start, for example to look up a name, does not start in a copy. `unblame check` shows that.

### Check that your system allows it

A normal user may make a network namespace inside a user namespace of their own, if the system allows it. To check, run this without sudo:

```sh
unshare --user --net true
```

If it prints nothing, it works. If unblame cannot make the namespace, it stops before any service starts, and says why. Common reasons:

- **Ubuntu 23.10 and later** limit user namespaces with AppArmor. `sysctl kernel.apparmor_restrict_unprivileged_userns` then shows 1. An administrator can allow them for every program with `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, which lasts until the next restart and makes the whole system less strict. Or they can allow them for unblame alone with an AppArmor profile, as [Ubuntu explains](https://discourse.ubuntu.com/t/understanding-apparmor-user-namespace-restriction/58007).
- `sysctl user.max_user_namespaces` shows 0.
- On some Debian systems, `sysctl kernel.unprivileged_userns_clone` shows 0.
- A container may not allow it.
