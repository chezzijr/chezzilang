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
    http.serve(l, hello)
    return
```

`serve(l: net.Listener, handler: fn(Request) -> Response) -> None!` accepts until the listener is
closed: a sibling task calls `l.close()`, `accept` then reports "accept on a closed listener" and
`serve` returns `?`. Every connection is handled by its own spawned task, which closes its socket in
a `defer`. Any OTHER accept error is `!e`.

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
duplicate wins); a `Content-Length` body read byte-exactly (bytes past the head are carried, so a
body split across packets decodes). A head over 64 KiB, an unknown method, a malformed line, a
version other than 1.0/1.1, a non-numeric or negative `Content-Length`, or any `Transfer-Encoding`
but `identity` is a `400` sent **before** the handler runs. The head is still drained to its
`\r\n\r\n` up to 1 MiB before that `400`, so a client that is still writing receives it instead of a
connection reset. Chunked requests, keep-alive and pipelining are not supported in this unit.

**Handler faults.** `handler` returns `Response`, not `Response!`. The serve loop runs the call under
`recover:`: a fault answers `500` with `handler failed: <fault text>` as the body, so one bad request
never ends the serve loop. Body text is explicit: `q.body.decode()` (strict) or `.decode_lossy()`
(display only) — the binary-carrier rule.

**Response framing.** `Connection: close` and a computed `Content-Length` are always sent; a handler
header named `content-length` or `connection` (case-insensitive) is dropped so the framing cannot
contradict itself. Other handler headers are sent in map (insertion) order. A `HEAD` response sends
the same head with no body. A failed write ends that one connection, never the loop. TLS is not
provided.
