# A link shortener

A small web service that ships as one file. It uses `std.http`, `std.url`, `std.log`, `std.crypto` and `std.signal`.

```sh
cd examples/apps/shortener
chezzi test                       # its tests
chezzi build                      # writes ./shortener
./shortener --addr 127.0.0.1:8080
```

In another terminal:

```
$ curl -d https://example.com/a/long/path http://127.0.0.1:8080/
http://127.0.0.1:8080/5f0c9a1e
$ curl -i http://127.0.0.1:8080/5f0c9a1e
HTTP/1.1 302 Found
location: https://example.com/a/long/path
```

- `src/main.chz` has the HTTP answers and the start and stop of the server. Ctrl-C or `SIGTERM` lets the running requests end.
- `src/store.chz` has the links. Each new link writes the whole file `links.json` again, which is enough for some thousand
  links. Run one process per file.
- `./shortener` needs neither `chezzi` nor the source: copy it to a Linux server and start it there.
- Behind a proxy, `--base https://sho.rt` sets the start of the short links.
- Anyone who reaches the address can make a link. Put your own login in front of it before you make it public.
