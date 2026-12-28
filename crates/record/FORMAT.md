# The recording file format

Version 2. `src/format.rs` writes it, and reads versions 1 and 2. [Versions](#versions) says what changed.

A recording holds the traffic between services: every request, with its reply. It is built so that a file that was cut off or damaged is always noticed, and every complete exchange before that point can still be read.

All numbers are unsigned and little-endian: the lowest byte comes first.

## File

| Part | Size | Content |
| --- | --- | --- |
| Magic | 8 bytes | `UNBLAME` and a line feed (`0a`) |
| Version | 4 bytes | `2` |
| Records | | One exchange record for each exchange, then one end record |

Nothing follows the end record. A file without one is cut off, even if its last exchange is complete: the recorder was stopped before it finished, or the end of the file was lost.

A reader must refuse a version it does not know.

## Record

| Part | Size | Content |
| --- | --- | --- |
| Length | 4 bytes | Size of the payload in bytes, at most 40 MiB |
| Payload checksum | 4 bytes | CRC-32C of the payload |
| Head checksum | 4 bytes | CRC-32C of the 8 bytes before it |
| Payload | Length | See below |

40 MiB is 41,943,040 bytes. The largest exchange the HTTP library lets through needs about 33.6 MiB: a request and a reply with a body of 16 MiB and 100 header lines of 8 KiB each. The rest is room for the name of the service. A reader treats a longer payload as damage.

The length has its own checksum, so a damaged length is not mistaken for a file that is cut off.

A checksum finds accidents. It does not stop someone from changing a recording on purpose.

## Payload

`text` and `bytes` are a 4-byte length and then that many bytes. `text` is UTF-8. `headers` is a 4-byte count, and then a name and a value, both `text`, for each header.

### Exchange

| Field | Type | Content |
| --- | --- | --- |
| Kind | 1 byte | `1` |
| Start | 8 bytes | When the request arrived |
| End | 8 bytes | When the reply came back |
| Service | text | The name of the service that was called |
| Method | text | Such as `POST` |
| Path | text | Such as `/reserve` |
| Headers | headers | The request headers |
| Body | bytes | The request body |
| Reply kind | 1 byte | `1`: a response. `0`: no reply |

Then, for a response:

| Field | Type | Content |
| --- | --- | --- |
| Status | 2 bytes | Such as `200` |
| Headers | headers | The response headers |
| Body | bytes | The response body |

Or, for no reply:

| Field | Type | Content |
| --- | --- | --- |
| Reason | text | Why there was no reply. For people to read, so its wording can change |

`Start` and `End` are not clock times. The recorder keeps one count for all the services it watches, and adds one for every request that arrives and every reply that comes back. This gives the exact order of everything in the recording.

Exchanges are written when they end, so an inner call comes before the call that made it. Sort by `Start` to get the order in which the requests arrived.

The `content-length`, `connection`, `transfer-encoding` and `trailer` headers are not recorded. They belong to one network connection, and the HTTP library writes its own. A chunked body is recorded in one piece, without its trailers.

There is one exception. A response that never has a body, such as the reply to a `HEAD` request, keeps its `content-length`, because it says how large the body would be.

### End

| Field | Type | Content |
| --- | --- | --- |
| Kind | 1 byte | `2` |
| Count | 8 bytes | The number of exchange records in the file |

## Example

A complete file with one exchange: `POST /reserve` with the body `a=1`, answered with `200` and `ok`. The bytes are in hex. A test compares this example with what the code writes.

```text
55 4e 42 4c 41 4d 45 0a  magic: "UNBLAME" and a line feed
02 00 00 00  version: 2
59 00 00 00  payload length: 89
41 4c c2 cb  CRC-32C of the payload
44 67 c5 77  CRC-32C of the 8 bytes before
01  kind: exchange
00 00 00 00 00 00 00 00  start: 0
01 00 00 00 00 00 00 00  end: 1
05 00 00 00  service length: 5
73 74 6f 63 6b  "stock"
04 00 00 00  method length: 4
50 4f 53 54  "POST"
08 00 00 00  path length: 8
2f 72 65 73 65 72 76 65  "/reserve"
01 00 00 00  number of request headers: 1
0a 00 00 00  name length: 10
78 2d 6f 72 64 65 72 2d 69 64  "x-order-id"
01 00 00 00  value length: 1
37  "7"
03 00 00 00  body length: 3
61 3d 31  "a=1"
01  reply: response
c8 00  status: 200
00 00 00 00  number of response headers: 0
02 00 00 00  body length: 2
6f 6b  "ok"
09 00 00 00  payload length: 9
e5 cf 48 1f  CRC-32C of the payload
ae 81 c6 23  CRC-32C of the 8 bytes before
02  kind: end
01 00 00 00 00 00 00 00  number of exchanges: 1
```

## Versions

| Version | Written by | Largest payload | What changed |
| --- | --- | --- | --- |
| 2 | unblame 0.2 | 40 MiB | The largest payload, so that bodies of 16 MiB fit |
| 1 | unblame 0.1 | 8 MiB | The first version |

The bytes are laid out the same way in both versions. Only the largest payload differs. A reader of version 2 reads version 1 files with the limit of version 1. A reader that knows only version 1 refuses a version 2 file as a version it does not know, instead of reporting a large record as damage.

## Changing the format

Any change to the bytes needs a new version number, so an old reader refuses the file instead of reading it wrong. Change this document in the same pull request.

## Privacy

A recording holds headers and bodies as they were sent, with any passwords and personal data in them. The file is created so that only the current user can read it, but nothing in it is hidden or encrypted. Do not record real traffic yet.
