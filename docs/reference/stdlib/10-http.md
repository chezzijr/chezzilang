### `std.http` — an HTTP/1.1 server
A minimal server, pure Chezzi over `std.net` (`import std.http`). One request per connection, as
Python `http.server`'s default: every response carries `Content-Length` and `Connection: close`.

```chezzi
import std.http as http
import std.net

fn hello(q: http.Request) -> http.Response:
    return http.text(200, "hello " + q.path)

fn main() -> None!:
    l := net.listen("127.0.0.1:8080")?
    http.serve(l, hello)?
    return

_ := main()
```

`serve(l: net.Listener, handler: fn(Request) -> Response, read_timeout_ms: int = 30000) -> None!`
accepts until the listener is closed: a sibling task calls `l.close()`, `accept` then reports
"accept on a closed listener" and `serve` returns `?`. Every connection is handled by its own spawned
task, which closes its socket in a `defer`. Any OTHER accept error is `!e`.

`read_timeout_ms` is the budget for **receiving one request** — the head and the body together, from
the first read to the last byte — and each response write gets the same bound (the default is 30 s).
A peer that goes silent, or dribbles a byte at a time, is therefore cut when the budget expires
rather than extending it per read; the request answers `408 Request Timeout` and the loop keeps
running. Pass `0` (or a negative value) to wait forever, as Python's `http.server` does by default.

| Type | Fields |
|---|---|
| `Request` | `method: str` · `path: str` (path only) · `query: str` (after `?`, `""` when absent) · `version: str` · `headers: Map[str, str]` (names lower-cased, values trimmed) · `body: bytes` |
| `Response` | `status: int` · `headers: Map[str, str]` · `body: bytes` |

| Builder | Response |
|---|---|
| `text(status, body: str)` | `Content-Type: text/plain; charset=utf-8`, body UTF-8 encoded |
| `bytes(status, body: bytes)` | no `Content-Type`, body byte-exact |
| `json(status, value: Json)` | `Content-Type: application/json`, `std.json.stringify(value)` encoded |

**Parsing.** A request line `METHOD SP target SP HTTP/1.1` (or `HTTP/1.0`) with a target starting
`/`; a known method (`GET HEAD POST PUT PATCH DELETE OPTIONS`); header lines `Name: value` (the last
duplicate wins, except `Content-Length` below); a `Content-Length` body read byte-exactly (bytes past
the head are carried, so a body split across packets decodes). A `400` is sent **before** the handler
runs for: a head over 64 KiB; an unknown method; a malformed line; a version other than 1.0/1.1;
whitespace between a header name and its `:` (RFC 9112 §5.1); a header name that is not an RFC 9110
token; two differing `Content-Length` values (RFC 9112 §6.3 would let a proxy read one and this
server the other); two differing `Transfer-Encoding` values (either order); a `Content-Length` that
is not `1*DIGIT`, including a present-but-empty one (`+5` and `1_0` are rejected, although
`str.to_int` itself takes them); a body over 64 MiB (`request body too large` — the body is
buffered, so the length is checked before reading it); or any `Transfer-Encoding` value, including a
present-but-empty one, other than exactly `identity`. The head is still drained to its `\r\n\r\n` up to
1 MiB before that `400`, so a client that is still writing receives it instead of a connection reset.
Chunked requests, keep-alive and pipelining are not supported in this unit.

**Handler faults.** `handler` returns `Response`, not `Response!`. The serve loop runs the call under
`recover:`: a fault answers `500` with `handler failed: <fault text>` as the body, so one bad request
never ends the serve loop. Body text is explicit: `q.body.decode()` (strict) or `.decode_lossy()`
(display only) — the binary-carrier rule.

**Response framing.** `Connection: close` and a computed `Content-Length` are always sent; a handler
header named `content-length` or `connection` (case-insensitive) is dropped so the framing cannot
contradict itself, and a header whose name is not a token is dropped. A CR or LF in a handler header
value becomes a space, so echoing untrusted text never splits the response into a second header or a
second response (Python's `http.server` writes it verbatim; Go's `net/http` does this replacement).
Other handler headers are sent in map (insertion) order. A `HEAD` response sends the same head with
no body. A failed write ends that one connection, never the loop. `_reason` covers the common
1xx-5xx phrases and falls back to `Unknown` for an unlisted code.

**One task per connection.** `serve` spawns a task per accepted connection; nothing caps how many
run at once. `read_timeout_ms` reclaims a silent connection, but a burst of live connections still
occupies one task and one fd each: front an internet-facing server with a reverse proxy or accept
limit. Closing the listener stops new accepts but does not join connections already in flight; a
`serve` caller that must deliver the last responses keeps its own task alive until they finish. TLS
is not provided.
