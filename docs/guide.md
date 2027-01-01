# User guide

unblame finds which change broke your services, and proves it. You tell it how to start the old and the new version of each service. It records the traffic while the failure happens. Then it replays that traffic against fresh copies of your services, with one change undone at a time. If undoing a change makes the failed requests work again, that change is the cause, confirmed by replay.

This guide runs one full example from start to end. Then it explains every command, every result, every setting of the config file, and the limits.

## What you need

- **Linux.** On Windows, use WSL 2.
- **User namespaces for normal users.** unblame runs every copy of your services in a network of its own, so that a replay can never reach a real system. To check that your system allows it, run this without sudo:

  ```sh
  unshare --user --net true
  ```

  If it prints nothing, it works. If not, see [Limits](#limits).
- **unblame itself.** Build it from source with [Rust](https://rustup.rs), then put it on your `PATH`:

  ```sh
  git clone https://github.com/Diafyx/unblame
  cd unblame
  cargo build --release -p unblame
  export PATH="$PWD/target/release:$PATH"
  ```

- **python3**, only for the example. Ubuntu and most other Linux systems have it.

## A full example

The folder [`docs/example`](example) holds a small shop made of two services. They are written in Python, with nothing but its standard library, so they are not part of unblame:

- **prices** ([`prices.py`](example/prices.py)) answers the price of an item in cents.
- **shop** ([`shop.py`](example/shop.py)) takes orders from customers. It asks prices for the price of the item, and answers with the total.

Both got an update at the same time. The new prices has a new price list, and the pen got lost in it. The new shop says thank you after each order. Since the updates, every order for pens fails. You can see which update is to blame. unblame cannot, so it has to find out.

### The config file

The config file lists the services and how to start each version. unblame reads `unblame.conf` in the current folder, unless you name another file with `--config`. This is [`unblame.conf`](example/unblame.conf) of the example:

<!-- file: example/unblame.conf -->
```text
# The example of the user guide, docs/guide.md: a shop that asks a price
# service for its prices. Both got an update.

# Customers send their orders to the shop.
entry = shop

[prices]
old = python3 {here}/prices.py 1 {port}
new = python3 {here}/prices.py 2 {port}

[shop]
old = python3 {here}/shop.py 1 {port} {prices}
new = python3 {here}/shop.py 2 {port} {prices}
```

- `entry` names the service that your customers call.
- Each service has a `new` command, which starts the version that runs now, and an `old` command, which starts the version from before the update. A service with an `old` command is a change that unblame can undo.
- unblame fills in the words in braces. `{port}` is a free port that the service must listen on. `{here}` is the folder of the config file. `{prices}` is the address of the service named prices, so the shop knows where to ask.

All settings are described in [The config file](#the-config-file-1) below.

### Step 1: check that every service starts

Go to the example folder:

```sh
cd docs/example
```

Then let unblame start every service once:

```console
$ unblame check
Read unblame.conf: 2 services, customers call shop.
Starting the new version of every service:
  prices  ready at 127.0.0.1:35441 after 0.1 s
  shop    ready at 127.0.0.1:35937 after 0.1 s, the entry
  Stopped them again.
Starting the old version of every service:
  prices  ready at 127.0.0.1:35571 after 0.1 s
  shop    ready at 127.0.0.1:43297 after 0.1 s, the entry
  Stopped them again.
Every service starts and stops. 2 changes can be tested: prices and shop.
```

unblame started prices first, because the shop needs its address. It waited until each service accepted connections, and stopped them again. The services of a copy run in a network of their own, so the addresses it prints are the way in from outside, not the addresses the services listen on. Run `unblame check` after every change to the config file. If a service does not start, unblame names it and shows the last lines it printed.

### Step 2: record the failure

Now record the traffic while the failure happens. The file [`send-orders.py`](example/send-orders.py) sends five orders to the shop, like customers would:

```console
$ unblame record orders.unblame -- python3 send-orders.py
Read unblame.conf: 2 services, customers call shop.
Starting the new version of every service, with a recorder in front of each one:
  prices  ready at 127.0.0.1:26903 after 0.1 s
  shop    ready at 127.0.0.1:24519 after 0.1 s
The recording holds everything the services send, with any passwords and personal data. Keep it private, and do not record real customers.
Send your requests to 127.0.0.1:35005
Running python3 with UNBLAME_ENTRY=127.0.0.1:35005. The recording stops when it ends.
2 x pen: 500 no price for pen
1 x book: 200 1 x book = 1200 cents
1 x lamp: 200 1 x lamp = 2500 cents
5 x pen: 500 no price for pen
3 x book: 200 3 x book = 3600 cents
The command ended (exit status: 0).
Recorded 10 requests in orders.unblame.
2 of the 5 requests to shop failed.
```

unblame started the new version of each service, with a recorder in front of each one. The shop got the address of the recorder in front of prices, so its calls to prices were recorded too: 5 orders and 5 calls to prices make 10 requests. unblame ran the command after `--`, with the address of the shop in the variable `UNBLAME_ENTRY`, and stopped when the command ended.

You can also send the requests yourself. Leave out the command, and unblame records until you press Enter or Ctrl-C:

```sh
unblame record by-hand.unblame
```

Then send requests to the address it prints, for example with curl:

```sh
curl -d 'item=pen&count=2' http://127.0.0.1:35005/order
```

The recording is complete however you stop it, even if unblame is killed.

### Step 3: find the cause

```console
$ unblame judge orders.unblame
Copy 1: the new version of every service
Copy 2: the new version of every service
Copy 3: the new version of every service
Copy 4: the old version of prices
Copy 5: the old version of prices
Copy 6: the old version of prices
Copy 7: the old version of shop
Copy 8: the old version of shop
Copy 9: the old version of shop
Undoing the change to one service at a time
2 of 5 recorded requests failed.
With nothing undone, the same requests fail again (3 replays).
  prices: confirmed by replay, undoing it fixes 2 of 2 failed requests (3 replays)
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
The cause is prices.
$ echo $?
0
```

unblame replayed the 5 orders against 9 fresh copies of the services. It sends only the requests from customers again. The shop in the copy calls prices by itself.

1. **Copies 1 to 3** run the new version of every service, as in the recording. The same 2 orders must fail again, or nothing else can be trusted.
2. **Copies 4 to 6** run the old prices. Both failed orders work, every time. So the update of prices is confirmed as the cause.
3. **Copies 7 to 9** run the old shop. The same orders still fail, so the update of the shop is ruled out.

Every replay runs 3 times, because a failure that comes and goes could make the wrong change look like the cause. The exit code 0 says that a cause was found.

## What the results mean

The report starts with how many of the recorded requests from customers failed. A request **fails** if its status is 500 or more, or if it got no reply. It **works** if its status is below 400.

Then come the replays with nothing undone. If every request gets the same status as in the recording, every time, the report says "With nothing undone, the same requests fail again" and goes on. If not, the copy does not behave like your real services did, and every change gets "cannot tell".

Then there is one line for each change:

| Result | What it means |
| --- | --- |
| **confirmed by replay** | With this change undone, failed requests work, in every replay. "Fixes 2 of 2" means all of them. If it fixes only some, the change is part of the cause, but not all of it. |
| **ruled out** | With only this change undone, the same requests fail, and nothing else goes wrong. |
| **cannot tell** | The replays do not show whether the change matters. The line says why. |

A failed request that is now refused, with a status like 404, does not count as fixed, because it may never reach the part that fails.

If no single change fixes every failed request, unblame replays once more with all the changes undone together, and the report has one more line, `all changes together: ...`. This tells two cases apart. If undoing them all fixes every failed request, the cause is among the changes, but more than one of them must be undone: for example, two changes that each break the same requests on their own. If it fixes nothing, the requests fail with the old version of every service too, so none of the changes caused them. This replay runs only when there is more than one change, every change could be tested, and the failure is stable. When one change is the cause, there are no extra copies.

In the first case, unblame then looks for the changes that must be undone together. First it undoes together the changes that fixed some failed requests on their own. Then it leaves out one change at a time, and keeps it out if the rest still fix every failed request. That is at most one more test for each change, so you know the most copies it can take. Each set it tries gets a line, and the last line names the set. For example, with two services `a` and `b` that each break every order on their own:

```text
  a: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  b: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  shop: ruled out, undoing it fixes 0 of 2 failed requests (3 replays)
  all changes together: confirmed by replay, undoing them fixes 2 of 2 failed requests (3 replays)
  b and shop together: ruled out, undoing them fixes 0 of 2 failed requests (3 replays)
  a and shop together: ruled out, undoing them fixes 0 of 2 failed requests (3 replays)
  a and b together: confirmed by replay, undoing them fixes 2 of 2 failed requests (3 replays)
The cause is a and b together: undoing both fixes every failed request.
```

Every change in the set is needed: leaving it out, from this set or a larger one, did not fix every failed request. But unblame does not try every set, so another, smaller set may work too. A set counts only if every replay with it undone fixes every failed request and nothing new goes wrong. If the replays of a set do not agree, the search stops and no cause is named.

The last line names the cause:

| Last line | What it means | Exit code |
| --- | --- | --- |
| The cause is prices. | Undoing this one change fixes every failed request. | 0 |
| Undoing any one of these fixes every failed request: ... | More than one change fixes everything on its own. | 0 |
| The cause is a and b together: ... | These changes must all be undone to fix every failed request. | 0 |
| Undoing all the changes together fixes none of the failed requests either, ... | The requests fail with the old versions too. The cause is not in the list, such as a change of data or of a service without an `old` command. | 3 |
| No single change fixes every failed request. ... | Undoing all the changes together fixes only some of the failed requests, makes other requests go wrong, or could not be tested. Or there is only one change. | 3 |
| No change that could be tested fixes every failed request. ... | A change could not be tested, because its old version did not start. It may be the cause. | 3 |
| No cause is named, because the failure is unstable. | The replays do not agree with each other. | 3 |

### After "cannot tell"

The line in the report says why. What to do:

- **The replays with nothing undone do not match the recording.** The copy does not start like your services did. Common reasons: the services keep data, and the copy starts without it (use the `files` setting); the answers depend on the time or on random numbers; the services need another machine, which a copy cannot reach; or a failure needs two requests at the same time. Fix that, then record again. If unblame says that a service sent nothing for too long, raise `timeout` in the config file and run `unblame judge` again.
- **"the replays do not agree, so the failure is unstable".** The failure comes and goes. Judge again with more replays, such as `--replays 10`. If it stays unstable, unblame cannot find the cause of this failure yet.
- **"because a copy with it undone did not start".** The `old` command of that service does not work. The report shows the first line of the error. `unblame check` shows the whole output. Fix the command and judge again.
- **"but ... requests go wrong in a new way".** Undoing the change fixed nothing, and broke something else. The old version may not fit the data or the other services any more.

### The report as JSON

For a script or a CI job, `unblame judge --json` prints the same report as one JSON object on one line. Nothing else goes to the normal output. The lines about the copies still go to the error output, and the exit codes are the same. For the example of step 3, with spaces and line breaks added here to make it easier to read:

```text
{
  "version": 1,
  "conclusion": "cause",
  "found": true,
  "causes": ["prices"],
  "needed": [],
  "requests": 5,
  "failures": 2,
  "baseline": {"replays": 3, "mismatches": 0},
  "changes": [
    {"change": "prices", "verdict": "confirmed", "fixed": 2, "new_problems": 0,
     "replays": 3, "unstable": false, "not_started": null},
    {"change": "shop", "verdict": "ruled_out", "fixed": 0, "new_problems": 0,
     "replays": 3, "unstable": false, "not_started": null}
  ],
  "together": null,
  "sets": [],
  "unstable": false,
  "timed_out": false
}
```

| Field | What it holds |
| --- | --- |
| `version` | The version of this format, now 1. A new field may come without a new version. A field that changes or goes away, or a new word in `conclusion`, gives a new version. |
| `conclusion` | What the last line of the report says: `cause` (one change), `any_of` (any one of several changes), `together` (a set of changes), `mismatch` (the replays with nothing undone do not match the recording), `unstable`, `untested` (a change could not be tested), `not_listed` (undoing all the changes fixes nothing), or `unknown`. |
| `found` | `true` if a cause is named. Then the exit code is 0. |
| `causes` | The changes that fix every failed request on their own. Undoing any one of them is enough. |
| `needed` | The changes that must be undone together, for `together`. Otherwise empty. |
| `requests`, `failures` | How many requests from customers the recording has, and how many of them failed. |
| `baseline` | The replays with nothing undone: how many ran, and how many requests did not get the recorded status in the last one. |
| `changes` | One result for each change, in the order of the config file. `change` is its name. |
| `together` | The result with all the changes undone together, with their names in `changes`. `null` if this was not tested. |
| `sets` | The smaller sets of changes tried, in order, each with its names in `changes`. |
| `unstable` | `true` if any replays did not agree with each other. |
| `timed_out` | `true` if a service sent nothing for longer than `timeout` in any replay. |

Each result has the same fields:

| Field | What it holds |
| --- | --- |
| `verdict` | `confirmed`, `ruled_out` or `cannot_tell`, as in the text report. |
| `fixed` | How many failed requests work in every replay. |
| `new_problems` | How many requests go wrong in a new way in at least one replay. |
| `replays` | How many replays the result is based on. 0 if it was not tested. |
| `unstable` | `true` if its replays did not agree. |
| `not_started` | Why its copy did not start, or `null`. |

## Commands

`unblame --help` lists every command and option:

```console
$ unblame --help
unblame finds which change broke your services, by replaying their traffic
with one change undone at a time.

Usage:
  unblame check [--config <file>]
  unblame record [--config <file>] <recording> [-- <command>...]
  unblame judge [--config <file>] [--replays <n>] [--json] <recording>

Commands:
  check   Start every service in the config file once, wait until each one
          accepts connections, and stop them again
  record  Start the new version of every service, with a recorder in front
          of each HTTP service, and save their traffic in <recording>, a
          new file. Records until you press Enter or Ctrl-C. With a
          command, runs it and stops when it ends. The command finds the
          address to send to in UNBLAME_ENTRY. The recording holds
          everything the services send, so keep it private. A service that
          sends nothing for 5 seconds counts as failed. Set `timeout` in
          the config file to give it longer.
  judge   Replay a recording with the change to one service undone at a
          time, and name the change that caused the failures. If none is
          the cause alone, find the changes that must be undone together

Options:
  -c, --config <file>   The config file [default: unblame.conf]
      --replays <n>     How many times judge runs each replay, from 1 to
                        100 [default: 3]
      --json            Print the report of judge as one JSON object. The
                        user guide describes its fields
  -h, --help            Show this help
  -V, --version         Show the version

Exit codes:
  0   Done, and no problem found. For judge: a cause was found
  1   A problem with the config file, the recording or a service
  2   A wrong command line
  3   judge found no cause

New to unblame? Start with the user guide:
https://github.com/Diafyx/unblame/blob/main/docs/guide.md

The config file is explained at
https://github.com/Diafyx/unblame/blob/main/crates/cli/CONFIG.md
```

More about each command:

- **`unblame check`** starts the new version of every service once. If some services have an `old` command, it then starts all of those on their old version together, with the rest on the new version. So it shows that every command works, but not every mix of versions.
- **`unblame record`** runs your services as they really run, on the network of this machine, so they can reach other machines while you record. It puts no recorder in front of a service with `http = no`. It never writes over a file: choose a new name for each recording. The command after `--` gets no input, and runs until it ends or you press Ctrl-C. If no request to the entry failed, the result says so, because then there is nothing to find. Record again while the failure happens.
- **`unblame judge`** first checks that the recording fits the config file: every service in the recording must be in the config file, and at least one request to the entry must have failed. Each copy is fresh, with its own folders and its own network. With the default number of replays, it starts up to `3 × (changes + 1)` copies. It stops early when more replays cannot change a result. The progress lines go to the error output, and the report to the normal output.

`unblame --version` prints the version.

## The config file

The config file has settings like `name = value`, services like `[shop]`, and comments that start with `#`.

The settings at the top, before the first service, are about the whole system:

| Setting | What it means |
| --- | --- |
| `entry` | The service your customers call. Required. |
| `wait` | How many seconds a service may take to accept connections, from 1 to 3600. The default is 30. |
| `timeout` | How many seconds a service may send nothing while it answers, before the request counts as failed, from 1 to 3600. The default is 5. Raise it for services with slow replies, such as reports. |

Each service has these settings:

| Setting | What it means |
| --- | --- |
| `new` | The command that starts the version that runs now. Required. |
| `old` | The command that starts the version from before the change. Only a service with an `old` command is a change that unblame tests. |
| `address` | Leave it out, and unblame picks a port and gives it to the service as `{port}`. Write `address = printed` for a service that picks its own port and prints its address, like `127.0.0.1:4000`, as the first line of its output. |
| `files` | A folder to copy into the service's own folder before it starts, so that it starts from a saved state. The path is from the folder of the config file. |
| `http` | Write `http = no` for a service that does not speak HTTP, such as a database or a cache. See [below](#services-that-do-not-speak-http). |

unblame fills in these words in a command:

| Word | Becomes |
| --- | --- |
| `{port}` | The port the service must listen on, at 127.0.0.1 or at all addresses. |
| `{dir}` | The service's own folder. It is empty, or holds a copy of `files`. The service also starts in it. |
| `{here}` | The folder of the config file. |
| `{prices}` | The address of the service named prices. Any service name works. |

A command is split at spaces. Quotes keep spaces in an argument. There is no shell: to use one, write `sh -c '...'`. A program name without a `/` is looked for on the `PATH`, and a path like `./prices` is taken from the folder of the config file.

### Services that do not speak HTTP

Most systems have a database or a cache. List it like any other service, and add `http = no`:

```ini
[db]
new = redis-server --port {port} --dir {dir}
files = saved-db
http = no

[shop]
new = ./shop --port {port} --db {db}
```

unblame starts it in every copy and stops it again. `unblame record` puts no recorder in front of it, so the other services call it directly and none of its traffic is recorded. Each copy starts it fresh, with only what `files` holds, so save the data it needs in a folder and name it with `files`. The entry must speak HTTP.

[CONFIG.md](../crates/cli/CONFIG.md) has every rule of the file.

## Limits

What unblame 0.3 can and cannot do:

- **Linux, one machine.** All services run on the machine where unblame runs.
- **Plain HTTP.** unblame records and replays HTTP between the services in the config file. It cannot read HTTPS. A service that does not speak HTTP, such as a database, can be in the config file with `http = no`. Its traffic is not recorded, and each copy starts it with only what `files` holds.
- **Connections.** A caller may send many requests on one connection (keep-alive). The recorders answer them one after another, in order, pass each one on to your service over a new connection, and record each one on its own. A recorder closes the connection when the caller asks for it with `connection: close`, when the caller speaks HTTP/1.0, or when the caller sends nothing for as long as `timeout` allows, 5 seconds by default. A reply that never ends does not work. A stream of server-sent events (`text/event-stream`) fails at once, with a message that says streams are not supported.
- **Bodies up to 16 MiB.** A request or a reply may have a body of at most 16 MiB. unblame holds each message in memory in full. While it records, the messages under way to and from all your services share 1 GiB of memory. A request that does not fit gets `503 Service Unavailable`. It is not in the recording: your service never got it, so it is not part of what your services did, and a replay could not send it, because unblame never read its body. A reply that does not fit gives the caller `502 Bad Gateway`, and the recording says why. At the end, `unblame record` says how many messages did not fit. So in the worst case, recording needs about 1 GiB for the messages, about 34 MiB more while one exchange goes into the file, and a small buffer for each connection. `unblame judge` holds the whole recording in memory, and during each replay about three times the traffic to the entry.
- **Slow services.** A service that sends nothing for 5 seconds counts as failed, both when recording and when replaying. The message then names `timeout`. Set `timeout` in the config file to give slow services longer, up to an hour.
- **One request at a time.** A replay sends the recorded requests one after another, each after the reply to the one before. A failure that needs load, or two requests at the same time, may not show up.
- **The same state.** A copy must start in the same state as your services did when you recorded. Use `files` for saved data.
- **No calls out of a copy.** The services of a copy reach each other and nothing else. A call to another machine fails at once, so a replay cannot charge a real card. A service that needs another machine to start does not start in a copy. This does not stop calls through a Unix socket, such as the socket of a local database, and it does not stop files.
- **User namespaces.** The copies need them. If your system does not allow them, unblame stops before any service starts and says why. On Ubuntu 23.10 and later, AppArmor blocks them for normal users. [CONFIG.md](../crates/cli/CONFIG.md#check-that-your-system-allows-it) explains how an administrator can allow them.
- **Record only test traffic.** A recording holds everything the services send, with any passwords and personal data. Nothing is hidden. Record test traffic, not real customers, and keep recordings private.
- **Sets of changes.** If the failure needs more than one change undone, unblame names one set where every change is needed. It does not try every set, so a smaller set may work too. It looks only if undoing all the changes together fixes every failed request.
