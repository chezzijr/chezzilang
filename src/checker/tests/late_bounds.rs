//! Checker tests: std module sources, Shared read, optional bounds, late conformance, Atomic Eq,
//! range literals.
//! Split out of `src/checker/tests.rs`. `super::*` is the parent module.

use super::*;

/// Every std file except the prelude, as `(dotted module, source)`.
fn std_module_sources() -> Vec<(String, String)> {
    use crate::native::std_embed::{STD_FILES, module_of};
    STD_FILES
        .iter()
        .map(|(rel, src)| (format!("std.{}", module_of(rel)), src.to_string()))
        .filter(|(module, _)| module != "std.prelude")
        .collect()
}

/// The identifier a declaration line starts with, after its keyword prefix.
fn leading_ident(rest: &str) -> String {
    rest.chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

/// TICKET-243: a `_` name a std module declares is internal to std. The grid is every
/// `RWSHARED_VIEWS` primitive, every top-level `_` name of every std file, and every `_` method of
/// every std struct or enum, each rejected in a user module; the control cells stay accepted.
#[test]
fn std_internal_names_are_hidden_from_user_modules() {
    // (a) every container primitive: a user module rejects it and names the collection; a std
    // caller exists.
    let callers = [
        include_str!("../../../std/concurrency/collection.chz"),
        include_str!("../../../std/concurrency/sync.chz"),
    ];
    for (head, coll, names) in super::expr::RWSHARED_VIEWS {
        let init = match *head {
            "List" => "[1, 2]",
            "Map" => "{\"a\": 1}",
            "Set" => "{1, 2}",
            other => panic!("no initializer for head {other}"),
        };
        let help = format!("use {coll} from std.concurrency.collection");
        for prim in *names {
            let name = prim.name();
            let src = format!(
                "import RwShared from std.concurrency\nfn main() {{\n    r := RwShared({init})\n    r.{name}()\n}}\nmain()\n"
            );
            let errs = check_entry(&src);
            assert!(
                errs.iter().any(|e| e.message.contains("has no method")
                    && e.help.as_deref() == Some(help.as_str())),
                "{head} r.{name}(): expected `has no method` with help {help:?}, got: {errs:?}"
            );
            let call = format!(".{name}(");
            assert!(
                callers.iter().any(|c| c.contains(&call)),
                "RWSHARED_VIEWS lists {name} for {head} but no std caller writes `{call}`"
            );
        }
    }

    // (b) every top-level `_` name and every `_` method of every std file.
    let mut members: Vec<(String, String)> = Vec::new();
    let mut methods = std::collections::BTreeSet::new();
    let mut fields = std::collections::BTreeSet::new();
    for (module, src) in std_module_sources() {
        let mut owner = String::new();
        for line in src.lines() {
            let body = line.trim_start();
            let indented = body.len() != line.len();
            if !indented {
                for kw in ["native struct ", "struct ", "enum "] {
                    if let Some(rest) = line.strip_prefix(kw) {
                        owner = leading_ident(rest);
                    }
                }
                for kw in [
                    "native fn _",
                    "fn _",
                    "struct _",
                    "enum _",
                    "protocol _",
                    "type _",
                ] {
                    if line.starts_with(kw) {
                        let name = leading_ident(&line[kw.len() - 1..]);
                        members.push((module.clone(), name));
                    }
                }
            } else {
                for kw in ["native fn _", "fn _"] {
                    if body.starts_with(kw) {
                        let name = leading_ident(&body[kw.len() - 1..]);
                        methods.insert((module.clone(), owner.clone(), name));
                    }
                }
                // A field line of a struct body: four spaces, `_name:`.
                if line.len() - body.len() == 4 && body.starts_with('_') {
                    let name = leading_ident(body);
                    if body[name.len()..].starts_with(':') {
                        fields.insert((module.clone(), owner.clone(), name));
                    }
                }
            }
        }
    }
    for want in [
        ("std.concurrency.executor", "_run_job"),
        ("std.concurrency.executor", "_Job"),
        ("std.fs", "_exists"),
        ("std.concurrency", "_PmapCell"),
    ] {
        assert!(
            members
                .iter()
                .any(|(m, n)| (m.as_str(), n.as_str()) == want),
            "the std walk did not collect {want:?}"
        );
    }
    for (module, name) in &members {
        let errs = check_entry(&format!("import {name} from {module}\n"));
        let miss = format!("'{name}' is private to module '{module}'");
        assert!(
            errs.iter().any(|e| e.message.contains(&miss)),
            "import {name} from {module}: expected {miss:?}, got: {errs:?}"
        );
        assert!(
            !errs.iter().any(|e| e.message.contains("import it from")
                || e.help
                    .as_deref()
                    .is_some_and(|h| h.contains("import it from"))),
            "import {name} from {module}: the hint names a sealed type: {errs:?}"
        );
    }
    // TICKET-295: the job body that seals a Task's channel is std-internal. `_run_job` encodes
    // its value with an empty kept set, so a call from a live heap would lose a capture's write.
    entry_rejects(
        "import std.concurrency.executor\nexecutor._run_job(fn(_) -> int: 1, 5, 5)\n",
        "'_run_job' is private to module 'std.concurrency.executor'",
    );
    entry_rejects(
        "import _run_job from std.concurrency.executor\n",
        "'_run_job' is private to module 'std.concurrency.executor'",
    );
    let want_methods: std::collections::BTreeSet<(String, String, String)> = [
        ("std.cancel", "Token", "_mark"),
        ("std.codec", "JsonSink", "_value"),
        ("std.codec", "JsonSink", "_begin"),
        ("std.codec", "JsonSink", "_end"),
        ("std.flag", "Flag", "_usage"),
        ("std.flag", "FlagSet", "_add"),
        ("std.log", "Level", "_rank"),
        ("std.log", "Logger", "_all"),
        ("std.concurrency.executor", "Executor", "_worker"),
        ("std.concurrency.broadcast", "Receiver", "_accept"),
        ("std.concurrency.broadcast", "Receiver", "_step"),
        ("std.net", "Listener", "_addr"),
        ("std.net", "Socket", "_keep"),
        ("std.io", "BufReader", "_fill"),
        ("std.io", "BufReader", "_line_end"),
        ("std.io", "BufReader", "_take_line"),
        ("std.io", "BufReader", "_held"),
        ("std.io", "BufReader", "_free"),
        ("std.io", "BufReader", "_put"),
        ("std.io", "BufReader", "_load"),
        ("std.io", "BufReader", "_take"),
        ("std.io", "File", "_refused"),
        ("std.io", "File", "_drop"),
        ("std.io", "File", "_error"),
        ("std.io", "BufWriter", "_fail"),
        ("std.request", "Client", "_headers"),
        ("std.request", "Client", "_limit"),
        ("std.request", "Multipart", "_add"),
        ("std.request", "Multipart", "_text"),
        ("std.http._conns", "Conns", "_mark"),
        ("std.http._conns", "Conns", "_full"),
        ("std.http._conns", "Conns", "_close"),
        ("std.http._conns", "Conns", "_wait"),
    ]
    .iter()
    .map(|(m, o, n)| (m.to_string(), o.to_string(), n.to_string()))
    .collect();
    assert_eq!(
        methods, want_methods,
        "a std `_` method needs a call cell below before it joins this set"
    );
    // TICKET-289: a std struct's `_` field is hidden from user modules (`struct_field_ty`). Every
    // one the walk found needs a read cell below, a write cell for `Task`, and no help line that
    // names it.
    let want_fields: std::collections::BTreeSet<(String, String, String)> = [
        ("std.concurrency.executor", "Task", "_ch"),
        ("std.concurrency.executor", "Task", "_out"),
        ("std.concurrency.executor", "Task", "_state"),
        ("std.concurrency.executor", "Task", "_tok"),
        ("std.concurrency.executor", "Task", "_lock"),
        ("std.concurrency.executor", "Executor", "_q"),
        ("std.concurrency.executor", "Executor", "_done"),
        ("std.concurrency.executor", "Executor", "_joined"),
        ("std.concurrency.executor", "Executor", "_shut"),
        ("std.concurrency.executor", "Executor", "_cancel"),
        ("std.concurrency.executor", "Executor", "_join"),
        ("std.concurrency.executor", "Executor", "_cur"),
        ("std.concurrency.executor", "Executor", "_n"),
        ("std.concurrency.broadcast", "Receiver", "_ch"),
        ("std.concurrency.broadcast", "Receiver", "_next"),
        ("std.concurrency.broadcast", "Receiver", "_held"),
        ("std.concurrency.broadcast", "Receiver", "_lock"),
        ("std.concurrency.broadcast", "Broadcast", "_cap"),
        ("std.concurrency.broadcast", "Broadcast", "_hub"),
        ("std.concurrency.sync", "Once", "_f"),
        ("std.concurrency.sync", "Once", "_state"),
        ("std.concurrency.sync", "Semaphore", "_permits"),
        ("std.concurrency.sync", "Event", "_st"),
        ("std.concurrency.sync", "Ticker", "_ticks"),
        ("std.concurrency.sync", "Ticker", "_stop"),
        ("std.codec", "Decoder", "_prefix"),
        ("std.datetime", "Zone", "_rule"),
        ("std.io", "BufReader", "_src"),
        ("std.io", "BufReader", "_buf"),
        ("std.io", "BufReader", "_pos"),
        ("std.io", "BufReader", "_done"),
        ("std.io", "BufReader", "_lines"),
        ("std.io", "BufReader", "_at"),
        ("std.io", "BufReader", "_end"),
        ("std.io", "BufReader", "_step"),
        ("std.io", "BufReader", "_bad"),
        ("std.io", "BufReader", "_long"),
        ("std.io", "File", "_fd"),
        ("std.io", "File", "_in"),
        ("std.io", "File", "_cut"),
        ("std.io", "BufWriter", "_dst"),
        ("std.io", "BufWriter", "_size"),
        ("std.io", "BufWriter", "_buf"),
        ("std.io", "BufWriter", "_err"),
        ("std.io", "Buffer", "_data"),
        ("std.io", "Buffer", "_pos"),
        ("std.log", "Logger", "_lock"),
        ("std.log", "Logger", "_json"),
        ("std.log", "Logger", "_fields"),
        ("std.net", "Socket", "_fd"),
        ("std.net", "Socket", "_carry"),
        ("std.net", "Socket", "_limit"),
        ("std.net", "Listener", "_fd"),
        ("std.net", "UdpSocket", "_fd"),
        ("std.process", "Child", "_process"),
        ("std.process", "Child", "_in"),
        ("std.process", "Child", "_out"),
        ("std.process", "Child", "_err"),
        ("std.process", "ChildReader", "_child"),
        ("std.process", "ChildReader", "_err"),
        ("std.process", "ChildWriter", "_child"),
        ("std.request", "StreamResponse", "_from"),
        ("std.request", "Multipart", "_boundary"),
        ("std.request", "Multipart", "_parts"),
        ("std.request", "Multipart", "_at"),
        ("std.request", "Multipart", "_ended"),
        ("std.http._headers", "Headers", "_pairs"),
        ("std.http._conns", "Conns", "_open"),
        ("std.http._conns", "Conns", "_next"),
        ("std.http._conns", "Conns", "_hurry"),
        ("std.http._conns", "Conns", "_lock"),
        ("std.http._conns", "Conns", "_wake"),
        ("std.url", "Url", "_text"),
        ("std.url", "Url", "_scheme"),
        ("std.url", "Url", "_user"),
        ("std.url", "Url", "_password"),
        ("std.url", "Url", "_host"),
        ("std.url", "Url", "_port"),
        ("std.url", "Url", "_path"),
        ("std.url", "Url", "_query"),
        ("std.url", "Url", "_fragment"),
        ("std.url._query", "Query", "_pairs"),
    ]
    .iter()
    .map(|(m, o, n)| (m.to_string(), o.to_string(), n.to_string()))
    .collect();
    assert_eq!(
        fields, want_fields,
        "a std `_` field needs a read cell below before it joins this set"
    );
    let task = "import Executor from std.concurrency.executor\nimport std.cancel\nfn f(_: cancel.Token) -> int { return 1 }\nex := Executor.new(1)\nt := ex.submit(f)\n";
    let bcast = "import Broadcast from std.concurrency.broadcast\nb := Broadcast[int].new(2)\nrx := b.subscribe()\n";
    let codec =
        "import json_decoder from std.codec\nimport std.json\nd := json_decoder(json.Json.Null)\n";
    let io = "import std.io\nb := io.Buffer()\nr := io.BufReader(b)\nw := io.buffered(b)\nf := io.stdout()\n";
    let child = "import std.process\nc := process.spawn_child(\"true\") ?? panic(\"spawn\")\n";
    let net = "import std.net\nl := net.listen(\"127.0.0.1:0\").unwrap()\ns := net.connect(l.addr().unwrap()).unwrap()\nu := net.udp_bind(\"127.0.0.1:0\").unwrap()\n";
    let request = "import std.request\nm := request.Multipart()\nh := request.Headers()\nc := request.Client()\nr := request.stream(\"GET\", \"\").unwrap()\n";
    let url = "import std.url\nu := url.parse(\"http://h\").unwrap()\nq := url.Query()\n";
    let conns = "import std.http._conns as conns\nc := conns.Conns(1)\n";
    for (setup, recv, _ty, name) in [
        (request, "r", "StreamResponse", "_from"),
        (request, "m", "Multipart", "_boundary"),
        (request, "m", "Multipart", "_parts"),
        (request, "m", "Multipart", "_at"),
        (request, "m", "Multipart", "_ended"),
        (request, "h", "Headers", "_pairs"),
        (conns, "c", "Conns", "_open"),
        (conns, "c", "Conns", "_next"),
        (conns, "c", "Conns", "_hurry"),
        (conns, "c", "Conns", "_lock"),
        (conns, "c", "Conns", "_wake"),
        (url, "u", "Url", "_text"),
        (url, "u", "Url", "_scheme"),
        (url, "u", "Url", "_user"),
        (url, "u", "Url", "_password"),
        (url, "u", "Url", "_host"),
        (url, "u", "Url", "_port"),
        (url, "u", "Url", "_path"),
        (url, "u", "Url", "_query"),
        (url, "u", "Url", "_fragment"),
        (url, "q", "Query", "_pairs"),
        ("import std.log\nlg := log.new()\n", "lg", "Logger", "_lock"),
        ("import std.log\nlg := log.new()\n", "lg", "Logger", "_json"),
        (
            "import std.log\nlg := log.new()\n",
            "lg",
            "Logger",
            "_fields",
        ),
        (child, "c", "Child", "_process"),
        (child, "c", "Child", "_in"),
        (child, "c", "Child", "_out"),
        (child, "c", "Child", "_err"),
        (child, "c.stdout()", "ChildReader", "_child"),
        (child, "c.stdout()", "ChildReader", "_err"),
        (child, "c.stdin()", "ChildWriter", "_child"),
        (io, "r", "BufReader", "_src"),
        (io, "r", "BufReader", "_buf"),
        (io, "r", "BufReader", "_pos"),
        (io, "r", "BufReader", "_done"),
        (io, "r", "BufReader", "_lines"),
        (io, "r", "BufReader", "_at"),
        (io, "r", "BufReader", "_end"),
        (io, "r", "BufReader", "_step"),
        (io, "r", "BufReader", "_bad"),
        (io, "r", "BufReader", "_long"),
        (io, "f", "File", "_fd"),
        (net, "s", "Socket", "_fd"),
        (net, "s", "Socket", "_carry"),
        (net, "s", "Socket", "_limit"),
        (net, "l", "Listener", "_fd"),
        (net, "u", "UdpSocket", "_fd"),
        (io, "f", "File", "_in"),
        (io, "f", "File", "_cut"),
        (io, "w", "BufWriter", "_dst"),
        (io, "w", "BufWriter", "_size"),
        (io, "w", "BufWriter", "_buf"),
        (io, "w", "BufWriter", "_err"),
        (io, "b", "Buffer", "_data"),
        (io, "b", "Buffer", "_pos"),
        (codec, "d", "Decoder", "_prefix"),
        (
            "import std.datetime\nz := datetime.zone(\"UTC\").unwrap()\n",
            "z",
            "Zone",
            "_rule",
        ),
        (task, "t", "Task[int]", "_ch"),
        (task, "t", "Task[int]", "_out"),
        (task, "t", "Task[int]", "_state"),
        (task, "t", "Task[int]", "_tok"),
        (task, "t", "Task[int]", "_lock"),
        (task, "ex", "Executor", "_q"),
        (task, "ex", "Executor", "_done"),
        (task, "ex", "Executor", "_joined"),
        (task, "ex", "Executor", "_shut"),
        (task, "ex", "Executor", "_cancel"),
        (task, "ex", "Executor", "_join"),
        (task, "ex", "Executor", "_cur"),
        (task, "ex", "Executor", "_n"),
        (bcast, "rx", "Receiver[int]", "_ch"),
        (bcast, "rx", "Receiver[int]", "_next"),
        (bcast, "rx", "Receiver[int]", "_held"),
        (bcast, "rx", "Receiver[int]", "_lock"),
        (bcast, "b", "Broadcast[int]", "_cap"),
        (bcast, "b", "Broadcast[int]", "_hub"),
    ] {
        let src = format!("{setup}print({recv}.{name})\n");
        let errs = check_entry(&src);
        assert!(
            errs.iter().any(|e| e
                .message
                .contains(&format!("'{name}' is private to module"))),
            "{recv}.{name}: expected `is private to module`, got: {errs:?}"
        );
        assert!(
            !errs
                .iter()
                .any(|e| e.help.as_deref().is_some_and(|h| h.contains(name))),
            "{recv}.{name}: the help names the hidden field: {errs:?}"
        );
    }
    // A write is sealed too; a public method is not.
    entry_rejects(
        &format!("{task}t._ch = Channel[int!](1)\n"),
        "'_ch' is private to module",
    );
    entry_ok(&format!("{task}print(t.get())\nprint(t.done())\n"));
    entry_rejects(
        "import std.cancel\nt := cancel.manual()\nt._mark()\n",
        "'_mark' is private to module 'std.cancel'",
    );
    entry_ok("import std.cancel\nt := cancel.manual()\nt.cancel()\nassert t.cancelled()\n");
    for call in ["_value(\"1\")", "_begin(\"[\")", "_end(\"]\")"] {
        let name = leading_ident(call);
        entry_rejects(
            &format!("import JsonSink from std.codec\ns := JsonSink([], false, 0)\ns.{call}\n"),
            &format!("'{name}' is private to module 'std.codec'"),
        );
    }
    let flag = "import std.flag\nfs := flag.new()\nf := fs.int(\"n\", 1, \"h\")\n";
    entry_rejects(
        &format!("{flag}print(f._usage(\"int\"))\n"),
        "'_usage' is private to module 'std.flag'",
    );
    entry_rejects(
        &format!("{flag}fs._add(\"m\", fs.flags[\"n\"])\n"),
        "'_add' is private to module 'std.flag'",
    );
    entry_ok(&format!("{flag}print(f.value, fs.usage())\n"));
    entry_rejects(
        "import std.log\nprint(log.Level.Info._rank())\n",
        "'_rank' is private to module 'std.log'",
    );
    entry_rejects(
        "import std.log\nprint(log.new()._all({}))\n",
        "'_all' is private to module 'std.log'",
    );
    entry_ok("import std.log\nprint(log.Level.Info < log.Level.Warn)\n");
    for (call, name) in [
        ("r._fill()", "_fill"),
        ("r._line_end()", "_line_end"),
        ("r._take_line(0)", "_take_line"),
        ("r._held()", "_held"),
        ("r._free()", "_free"),
        ("r._put(b\"x\")", "_put"),
        ("r._load(1)", "_load"),
        ("r._take(1)", "_take"),
        ("f._refused(\"x\")", "_refused"),
        ("f._drop()", "_drop"),
        ("f._error(\"x\", \"y\", \"z\")", "_error"),
        ("w._fail(\"x\")", "_fail"),
    ] {
        entry_rejects(
            &format!("{io}_ := {call}\n"),
            &format!("'{name}' is private to module 'std.io'"),
        );
    }
    for (call, name) in [
        ("c._headers({})", "_headers"),
        ("c._limit(1)", "_limit"),
        ("m._add(\"x\")", "_add"),
        ("m._text(\"x\")", "_text"),
    ] {
        entry_rejects(
            &format!("{request}{call}\n"),
            &format!("'{name}' is private to module 'std.request'"),
        );
    }
    for (call, name) in [
        ("c._mark(1, conns.State.Idle)", "_mark"),
        ("c._full()", "_full"),
        ("c._close(conns.State.Idle, 1)", "_close"),
        ("c._wait(1)", "_wait"),
    ] {
        entry_rejects(
            &format!("{conns}_ := {call}\n"),
            &format!("'{name}' is private to module 'std.http._conns'"),
        );
    }
    entry_rejects(
        &format!("{net}_ := l._addr(\"addr\")\n"),
        "'_addr' is private to module 'std.net'",
    );
    entry_rejects(
        &format!("{net}s._keep(b\"x\")\n"),
        "'_keep' is private to module 'std.net'",
    );
    // TICKET-288: a `Receiver`'s `_` methods are hidden as `Token._mark` is; `recv` stays public.
    for (call, name) in [("rx._accept(1)", "_accept"), ("rx._step(true)", "_step")] {
        entry_rejects(
            &format!(
                "import Broadcast from std.concurrency.broadcast\nb := Broadcast[int].new(2)\nrx := b.subscribe()\n{call}\n"
            ),
            &format!("'{name}' is private to module 'std.concurrency.broadcast'"),
        );
    }
    entry_ok(
        "import Broadcast from std.concurrency.broadcast\nb := Broadcast[int].new(2)\nrx := b.subscribe()\nb.send(1)\nprint(rx.recv())\n",
    );
    entry_ok(
        "struct S {\n    n: int\n    fn _helper(self) -> int {\n        return self.n\n    }\n}\nprint(S(1)._helper())\n",
    );
    entry_ok("import pmap from std.concurrency\nprint(pmap([1], fn(x: int) -> int: x))\n");
    // The seal is for EVERY module: a user module's `_` member and `_` type are private too.
    let errs = check_files(&[
        (
            "lib.chz",
            "fn _secret() -> int {\n    return 7\n}\nstruct _Hid {\n    n: int\n}\n",
        ),
        (
            "main.chz",
            "import _secret, _Hid from lib\nimport lib\nprint(_secret(), lib._secret(), _Hid(2).n)\n",
        ),
    ]);
    assert!(
        errs.iter()
            .filter(|e| e.message.contains("is private to module 'lib'"))
            .count()
            >= 3,
        "a user module's `_` names stay private: {errs:?}"
    );
    // A native `_` method is no field either, and witnesses no user protocol.
    entry_rejects(
        "import RwShared from std.concurrency\nr := RwShared([1])\nf := r._len\n",
        "has no field '_len'",
    );
    entry_rejects(
        "import RwShared from std.concurrency\nprotocol P {\n    fn _len(self) -> int\n}\nfn f[T: P](x: T) -> int {\n    return x._len()\n}\nprint(f(RwShared([1])))\n",
        "does not satisfy P",
    );

    // (c) the native `_` method, and the public surface beside every sealed name.
    let errs = check_entry(
        "import Executor from std.concurrency.executor\nex := Executor.new(1)\nex._worker(0)\n",
    );
    assert!(
        errs.iter()
            .any(|e| e.message.contains("'_worker' is private to module")),
        "{errs:?}"
    );
    assert!(
        !errs
            .iter()
            .any(|e| e.help.as_deref().is_some_and(|h| h.contains("_worker"))),
        "the help names the hidden method: {errs:?}"
    );
    entry_ok(
        "import std.fs\nimport std.concurrency\nimport ConcurrentList from std.concurrency.collection\nimport Executor from std.concurrency.executor\nprint(fs.exists(\"x\"))\nh := Executor.new(1).submit(fn(_): 4)\nprint(h)\nConcurrentList[int].new().push(1)\n",
    );
}

/// TICKET-246: `Shared[T]` gains `read(f)` (M3.3: the closure runs in the caller's task on the live
/// value and its result is returned).
#[test]
fn shared_has_a_read_method() {
    entry_ok(
        "import Shared from std.concurrency\nfn main() {\n    s := Shared([1, 2, 3])\n    n := s.read(fn(l: List[int]) -> int: l.len())\n    print(n)\n}\nmain()\n",
    );
}

/// A box closure (`Shared.update`, `Shared.read`, `RwShared.write`, `RwShared.read`) runs in its
/// caller's task, and an Executor job holds its captures by handle. So no method has a capture
/// floor and every cell is `ok` (Go: a goroutine and a closure under `mu.Lock()` write their captures). Grid:
/// method x {direct write in a literal closure, direct write in a closure value, write through a
/// callee, read only, a closure that mutates only its parameter}.
#[test]
fn every_closure_method_accepts_a_captured_write() {
    // (owner, method, receiver setup, a call with `{F}` for the closure, the closure's parameter).
    let user_rows = [
        (
            "Shared",
            "update",
            "r := Shared(1)",
            "r.update({F})",
            "x: int",
        ),
        (
            "Shared",
            "read",
            "r := Shared(1)",
            "_ := r.read({F})",
            "x: int",
        ),
        (
            "RwShared",
            "write",
            "r := RwShared(1)",
            "r.write({F})",
            "x: int",
        ),
        (
            "RwShared",
            "read",
            "r := RwShared(1)",
            "_ := r.read({F})",
            "x: int",
        ),
    ];
    entry_ok(
        "import Executor from std.concurrency.executor\nfn main() {\n    ex := Executor.new(1)\n    t := ex.submit(fn(_) -> int: 1)\n    print(t.get())\n    ex.shutdown()\n}\nmain()\n",
    );
    // A pool job still holds its captures by handle: submitting a closure that writes a captured
    // list is legal, as a box closure's write is (no method has a capture floor).
    entry_ok(
        "import Executor from std.concurrency.executor\nfn main() {\n    seen: List[int] = []\n    ex := Executor.new(1)\n    ex.submit(fn(_): seen.push(1))\n    ex.shutdown()\n}\nmain()\n",
    );
    for (owner, method, setup, call, param) in user_rows {
        let ret = if param.is_empty() { "()" } else { "int" };
        let tail = if param.is_empty() { "" } else { "x + " };
        let program = |pre: &str, f: &str| {
            format!(
                "import Atomic, AtomicInt, RwShared, Shared from std.concurrency\nfn keep(xs: List[int]) -> int {{\n    xs.push(1)\n    return 1\n}}\nfn main() {{\n    seen: List[int] = []\n    {setup}\n{pre}    {}\n    print(seen)\n}}\nmain()\n",
                call.replace("{F}", f)
            )
        };
        let direct = format!("fn({param}): {tail}seen.remove(0)");
        let value = format!("    f := fn({param}) -> {ret}: {tail}seen.remove(0)\n");
        let value = if param.is_empty() {
            "    f := fn(): seen.push(1)\n".to_string()
        } else {
            value
        };
        let direct = if param.is_empty() {
            "fn(): seen.push(1)".to_string()
        } else {
            direct
        };
        let cell = |shape: &str, src: String| {
            let errs = check_entry(&src);
            assert!(
                errs.is_empty(),
                "{owner}.{method} x {shape}: want ok, got {errs:?}"
            );
        };
        cell("literal direct write", program("", &direct));
        cell("closure value direct write", program(&value, "f"));
        let callee = if param.is_empty() {
            "fn(): keep(seen)".to_string()
        } else {
            format!("fn({param}): {tail}keep(seen)")
        };
        cell("write through a callee", program("", &callee));
        let read = if param.is_empty() {
            "fn(): print(seen.len())".to_string()
        } else {
            format!("fn({param}): {tail}seen.len()")
        };
        cell("read only", program("", &read));
    }
    // A closure that mutates only its PARAMETER is the point of the box: `ok`.
    entry_ok(
        "import RwShared, Shared from std.concurrency\nfn bump(xs: List[int]) -> List[int] {\n    xs.push(1)\n    return xs\n}\nfn main() {\n    s := Shared([1])\n    s.update(fn(xs): bump(xs))\n    w := RwShared([1])\n    w.write(fn(xs): bump(xs))\n    print(s.read(fn(xs): xs.len()), w.get())\n}\nmain()\n",
    );
}

#[test]
fn inline_optional_never_satisfies_a_bound_through_its_payload() {
    let num = "import Num from std.ops\nfn double[T: Num](x: T) -> T {\n    return x + x\n}\n";
    let loc = "protocol Located {\n    fn line(self) -> int\n}\nstruct Tok {\n    n: int\n    fn line(self) -> int {\n        return self.n\n    }\n}\nfn where_is[T: Located](x: T) -> int {\n    return x.line()\n}\n";
    let cells: Vec<(&str, String)> = vec![
        ("num", format!("{num}print(double(?5))\n")),
        ("user-protocol", format!("{loc}n: int = where_is(?Tok(7))\n")),
        (
            "comparable",
            "import Comparable from std.cmp\nfn mx[T: Comparable](a: T, b: T) -> T {\n    return if a < b: b else: a\n}\nstruct NC {\n    n: int\n}\nprint(mx(?NC(1), ?NC(2)))\n".to_string(),
        ),
    ];
    let mut missed = Vec::new();
    for (name, src) in &cells {
        if !check_src(src)
            .iter()
            .any(|e| e.message.contains("does not satisfy"))
        {
            missed.push(*name);
        }
    }
    assert!(
        missed.is_empty(),
        "inline optional passed a bound unchecked in cells: {missed:?}"
    );
}

/// TICKET-250: a static method with a hook's name is not the hook, so the operator must reject it
/// exactly as the matching protocol bound does.
#[test]
fn static_method_is_not_a_hook_for_the_operator() {
    let cells = [
        (
            "index",
            r"fn index(a: int, k: int) -> int {
        return k
}",
            "print(c[2])",
        ),
        (
            "iter",
            r"fn iter(a: int) -> Iterator[int] {
        return [1].iter()
}",
            r"for x in c {
    print(x)
}",
        ),
        (
            "contains",
            r"fn contains(a: int, k: int) -> bool {
        return true
}",
            "print(2 in c)",
        ),
        (
            "set_index",
            r"fn set_index(a: int, k: int, v: int) {
        return
}",
            "c[1] = 2",
        ),
    ];
    let mut accepted = Vec::new();
    for (hook, method, use_site) in cells {
        let src = format!(
            "import Iterator from std.iter\nstruct C {{\n    n: int\n    {method}\n}}\nc := C(1)\n{use_site}\n"
        );
        if check_src(&src).is_empty() {
            accepted.push(hook);
        }
    }
    assert!(
        accepted.is_empty(),
        "operator accepted a static hook: {accepted:?}"
    );
}

/// TICKET-250 — a receiver-first method with a hook's name that `hook_verdict` rejects for its
/// shape warns, and only where the operator still accepts the type and silently skips the method
/// (`==`, `print`, `for` through the other iteration hook). A static
/// method never warns. A type the operator rejects never warns: that use is already a check error
/// carrying the reason, and a `Set`-like `fn add(self, item)` must stay silent.
#[test]
fn a_near_miss_hook_warns_only_where_the_operator_silently_skips_it() {
    // NOMINAL: the near-miss warning is gone. An unlisted method of a hook's name is an ordinary
    // method: no warning, and the operator skips it exactly as for an owner with no such method.
    let p = |m: &str| format!("struct P {{\n    v: int\n{m}}}\nx := P(1)\nprint(x.v)\n");
    let cases = [
        "    fn eq(self, o: P) -> bool {\n        return true\n    }\n",
        "    fn eq[U](self, o: U) -> bool {\n        return true\n    }\n",
        "    fn eq(self, other: P) -> int {\n        return 1\n    }\n",
        "    fn str(self) -> List[str] {\n        return [\"x\"]\n    }\n",
        "    fn str[T](self) -> str {\n        return \"x\"\n    }\n",
        "    fn eq(a: P, b: P) -> bool {\n        return true\n    }\n",
        "    fn str(reading: int) -> str {\n        return \"x\"\n    }\n",
        "    fn add(self, item: int) {}\n",
        "    fn index(self, a: int, b: int) -> int {\n        return a + b\n    }\n",
        "    fn hash(self) -> str {\n        return \"h\"\n    }\n",
        "    fn compare(self, other: P) -> int {\n        return 0\n    }\n",
    ];
    for m in cases {
        no_warn(&p(m));
    }
    no_warn(
        "struct Z {\n    fn hash(self) -> str {\n        return \"h\"\n    }\n}\nz := Z()\nprint(z)\n",
    );
    no_warn(
        "import Iterator from std.iter\nstruct C {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n    fn iter(self, k: int) -> Iterator[int] {\n        return [k].iter()\n    }\n}\nc := C(1)\nprint(c.n)\n",
    );
}

/// TICKET-250 (D4) — `hoist` defers every conformance question a type spelling asks until all
/// types of the module are inserted, so a type may ask it of itself or of a type declared later.
/// The negative rows prove a deferred obligation still runs.
#[test]
fn a_type_may_ask_conformance_of_a_type_declared_later() {
    let hash = "    fn hash(self) -> int {\n        return self.id\n    }\n    fn eq(self, other: Self) -> bool {\n        return self.id == other.id\n    }\n";
    // A method returns a `Set` of its own type.
    let own_set = |h: &str| {
        format!(
            "import Eq, Hashable from std.cmp\nstruct Node{list} {{\n    id: int\n{h}    fn peers(self) -> Set[Node] {{\n        return Set.from_iter([self, self])\n    }}\n}}\nprint(Node(1).peers().len())\n",
            list = if h.is_empty() { "" } else { "(Hashable)" }
        )
    };
    // A field is a `Map` keyed by a struct declared later.
    let later_key = |h: &str| {
        format!(
            "import Eq, Hashable from std.cmp\nstruct Reg {{\n    m: Map[R, int]\n}}\nstruct R{list} {{\n    id: int\n{h}}}\nr := Reg({{}})\nprint(r.m.len())\n",
            list = if h.is_empty() { "" } else { "(Hashable)" }
        )
    };
    ok(&own_set(hash));
    ok(&later_key(hash));
    // A bounded generic applied to the type being declared.
    ok(
        "protocol Named {\n    fn name(self) -> str\n}\nstruct Box[T: Named] {\n    v: T\n}\nstruct A(Named) {\n    nxt: Box[A]?\n    fn name(self) -> str {\n        return \"a\"\n    }\n}\na := A(None)\nprint(a.name())\n",
    );
    rejects(&own_set(""), "Set element type must implement Hashable");
    rejects(&later_key(""), "Map key type must implement Hashable");
    rejects(
        "protocol Named {\n    fn name(self) -> str\n}\nstruct Box[T: Named] {\n    v: T\n}\nstruct A {\n    nxt: Box[A]?\n}\na := A(None)\nprint(a)\n",
        "does not satisfy Named",
    );
    // A bounded type parameter keeps its bound when the obligation runs late.
    ok(
        "import Eq, Hashable from std.cmp\nstruct Reg[K: Hashable + Eq] {\n    m: Map[K, int]\n}\nr: Reg[int] = Reg({})\nprint(r.m.len())\n",
    );
}

/// TICKET-250 — an `Atomic` payload is rejected only when its `eq` is the `Eq` hook
/// (`Checker::hook_method`). A static `eq`, one that misnames its operand, and one that returns
/// `int` are ordinary methods: the payload compares structurally, so `cas` and `==` agree.
#[test]
fn an_atomic_payload_with_a_non_hook_eq_is_legal() {
    for owner in ["struct P {\n    v: int\n", "enum P {\n    A(int)\n"] {
        let mk = if owner.starts_with("struct") {
            "P(1)"
        } else {
            "P.A(1)"
        };
        for eq in [
            "    fn eq(a: int, b: int) -> bool {\n        return true\n    }\n",
            "    fn eq(self, other: P) -> int {\n        return 1\n    }\n",
        ] {
            // `Hashable` brings the `==` over the fields; a listed `Eq` would refuse the shape.
            let owner = owner.replacen(" {", "(Hashable) {", 1);
            let hash = "    fn hash(self) -> int {\n        return 1\n    }\n";
            entry_ok(&format!(
                "import Atomic from std.concurrency\nimport Hashable from std.cmp\n{owner}{hash}{eq}}}\na := Atomic({mk})\nprint(a.load() == {mk})\n"
            ));
        }
        // The hook itself is refused. Unlisted, the same `eq` is an ordinary method.
        entry_rejects(
            &format!(
                "import Atomic from std.concurrency\nimport Eq from std.cmp\n{}    fn eq(self, other: P) -> bool {{\n        return true\n    }}\n}}\na := Atomic({mk})\nprint(a.load() == {mk})\n",
                owner.replacen(" {", "(Eq) {", 1)
            ),
            "payload defines its own 'eq'",
        );
        entry_ok(&format!(
            "import Atomic from std.concurrency\n{owner}    fn eq(self, o: P) -> bool {{\n        return true\n    }}\n}}\na := Atomic({mk})\nprint(a.load())\n"
        ));
    }
}

/// TICKET-250 — `self` is the receiver only as the first parameter of a method declared in a
/// struct, enum or protocol body, un-annotated or annotated with the owner, with no default.
/// Every other parameter named `self` is a declaration error. A cell the parser rejects is
/// skipped: the grid asks only that no cell yields a typed non-receiver `self`.
#[test]
fn self_is_the_receiver_only_as_a_methods_first_parameter() {
    const ERR: &str = "'self' is only allowed as the first parameter of a method declared in a struct, enum or protocol body";
    // (kind, program with `{P}` for the parameter list, owner spelling, is a method owner)
    let kinds: [(&str, &str, &str, bool); 7] = [
        (
            "struct method",
            "struct S {\n    v: int\n    fn m({P}) -> int {\n        return 1\n    }\n}\n",
            "S",
            true,
        ),
        (
            "enum method",
            "enum E {\n    A\n    fn m({P}) -> int {\n        return 1\n    }\n}\n",
            "E",
            true,
        ),
        (
            "protocol method",
            "protocol Pr {\n    fn m({P}) -> int\n}\n",
            "Self",
            true,
        ),
        (
            "free fn",
            "fn m({P}) -> int {\n    return 1\n}\n",
            "int",
            false,
        ),
        (
            "nested fn in a method",
            "struct S {\n    v: int\n    fn outer(self) -> int {\n        fn m({P}) -> int {\n            return 1\n        }\n        return self.v\n    }\n}\n",
            "S",
            false,
        ),
        (
            "closure",
            "f := fn({P}) -> int: 1\nprint(f)\n",
            "int",
            false,
        ),
        (
            "extern fn",
            "extern \"libc\" {\n    fn m({P}) -> int\n}\n",
            "int",
            false,
        ),
    ];
    let mut bad: Vec<String> = Vec::new();
    for (kind, tmpl, owner, is_method) in kinds {
        for pos in ["first", "second", "absent", "twice"] {
            for ann in ["none", "owner", "other"] {
                for dflt in [false, true] {
                    let other = if owner.starts_with("int") {
                        "str"
                    } else {
                        "int"
                    };
                    let slf = match (ann, dflt) {
                        ("none", false) => "self".to_string(),
                        ("none", true) => "self = 1".to_string(),
                        ("owner", false) => format!("self: {owner}"),
                        ("owner", true) => format!("self: {owner} = 1"),
                        (_, false) => format!("self: {other}"),
                        (_, true) => format!("self: {other} = 1"),
                    };
                    let a = "a: int";
                    let params = match pos {
                        "first" => format!("{slf}, {a}"),
                        "second" => format!("{a}, {slf}"),
                        "absent" => a.to_string(),
                        _ => format!("{slf}, {slf}"),
                    };
                    let src = tmpl.replace("{P}", &params);
                    let receiver = is_method && pos == "first" && ann != "other" && !dflt;
                    let clean = receiver || pos == "absent";
                    let cell = format!("{kind} / {pos} / {ann} / default={dflt}");
                    let parsed = lexer::tokenize(&src)
                        .map_err(|e| format!("{e:?}"))
                        .and_then(|t| parser::parse(t).map_err(|e| format!("{e:?}")));
                    let errs: Vec<String> = match parsed {
                        Ok(module) => match check(&module) {
                            Ok(()) => Vec::new(),
                            Err(e) => e.into_iter().map(|e| e.message).collect(),
                        },
                        Err(parse) if clean => vec![format!("parse: {parse}")],
                        Err(_) => continue,
                    };
                    if clean && !errs.is_empty() {
                        bad.push(format!("{cell}: expected clean, got {errs:?}"));
                    }
                    if !clean && !errs.iter().any(|m| m.contains(ERR)) {
                        bad.push(format!("{cell}: expected the self error, got {errs:?}"));
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} cell(s) wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
    // S2-8: a free fn's `self` was an untyped parameter that took any argument.
    rejects("fn cast(self) -> int: self\nprint(cast(2.5))\n", ERR);
}

/// TICKET-250 (D5) — `Atomic[T]` over a bare type parameter must carry the sealed bound
/// `StructuralEq`, which `std.concurrency` declares and an import licenses. Without the bound a
/// payload with the `eq` hook reached `Atomic` by substitution: `==` said `true`, `cas` said `false`.
#[test]
fn an_atomic_payload_parameter_must_carry_structural_eq() {
    const MK: &str = "(v: T) -> Atomic[T] {\n    return Atomic(v)\n}\n";
    const HOOKED: &str = "import Eq from std.cmp\nstruct P(Eq) {\n    n: int\n    fn eq(self, other: P) -> bool {\n        return true\n    }\n}\n";
    const UNKNOWN: &str = "unknown name 'StructuralEq' in bound on 'T'; import it from std.concurrency (`import StructuralEq from std.concurrency`)";
    // The unbounded parameter is refused, in a signature and in a struct field.
    entry_rejects(
        &format!("import Atomic from std.concurrency\nfn mk[T]{MK}"),
        "Atomic[T] payload 'T' must carry the bound StructuralEq (import it from std.concurrency)",
    );
    entry_rejects(
        "import Atomic from std.concurrency\nstruct H[T] {\n    a: Atomic[T]\n}\n",
        "payload 'T' must carry the bound StructuralEq",
    );
    // A parameter nested in the payload is the same hole.
    entry_rejects(
        "import Atomic from std.concurrency\nfn f[T](a: Atomic[List[T]]) -> int {\n    return 1\n}\n",
        "payload 'T' must carry the bound StructuralEq",
    );
    // Another bound does not stand in for it.
    entry_rejects(
        &format!(
            "import Hashable from std.cmp\nimport Atomic from std.concurrency\nfn mk[T: Hashable]{MK}"
        ),
        "must carry the bound StructuralEq",
    );
    // The bound checks under both import forms and as a `where` clause.
    entry_ok(&format!(
        "import Atomic, StructuralEq from std.concurrency\nfn mk[T: StructuralEq]{MK}print(mk(3).load())\n"
    ));
    entry_ok(&format!(
        "import Atomic, StructuralEq from std.concurrency\nfn mk[T: StructuralEq]{MK}print(mk([1]).load())\n"
    ));
    entry_ok(
        "import Atomic, StructuralEq from std.concurrency\nstruct H[T: StructuralEq] {\n    a: Atomic[T]\n}\nh := H(Atomic(1))\n",
    );
    // `Atomic` alone does not license the bound's name; neither does no import at all.
    entry_rejects(
        &format!("import Atomic from std.concurrency\nfn mk[T: StructuralEq]{MK}"),
        UNKNOWN,
    );
    rejects(
        "fn f[T: StructuralEq](v: T) -> T {\n    return v\n}\n",
        UNKNOWN,
    );
    // A module's own `protocol StructuralEq` wins over the imported name.
    const OWN: &str = "import std.concurrency\nprotocol StructuralEq {\n    fn tag(self) -> int\n}\nstruct Q(StructuralEq) {\n    fn tag(self) -> int {\n        return 7\n    }\n}\nfn f[T: StructuralEq](v: T) -> int {\n    return v.tag()\n}\n";
    entry_ok(&format!("{OWN}print(f(Q()))\n"));
    entry_rejects(
        &format!("{OWN}print(f(3))\n"),
        "does not satisfy StructuralEq",
    );
    // The bound is sealed: a type that reaches the `eq` hook does not satisfy it.
    for call in ["mk(P(1))", "mk([P(1)])", "mk((1, ?P(1)))"] {
        entry_rejects(
            &format!(
                "import Atomic, StructuralEq from std.concurrency\n{HOOKED}fn mk[T: StructuralEq]{MK}x := {call}\n"
            ),
            "does not satisfy StructuralEq",
        );
    }
    // A method named `eq` that is not the hook leaves the type structural: a legal payload, direct
    // and through the bound, for a struct and for an enum.
    for eq in [
        "fn eq(a: P, b: P) -> bool {\n        return true\n    }",
        "fn eq(self, other: P) -> int {\n        return 1\n    }",
    ] {
        for (decl, val) in [
            ("struct P {\n    n: int\n", "P(1)"),
            ("enum P {\n    A(int)\n", "P.A(1)"),
        ] {
            entry_ok(&format!(
                "import Atomic, StructuralEq from std.concurrency\n{decl}    {eq}\n}}\nfn mk[T: StructuralEq]{MK}a := Atomic({val})\nb := mk({val})\n"
            ));
        }
    }
    // An UNLISTED `eq` is an ordinary method, so the payload stays structural.
    entry_ok(&format!(
        "import Atomic, StructuralEq from std.concurrency\nstruct P {{\n    n: int\n    fn eq(self, o: P) -> bool {{\n        return true\n    }}\n}}\nfn mk[T: StructuralEq]{MK}x := mk(P(1))\n"
    ));
    // Must still fail: the direct spelling of a hooked payload.
    entry_rejects(
        &format!("import Atomic from std.concurrency\n{HOOKED}a := Atomic(P(1))\n"),
        "payload defines its own 'eq'",
    );
}

#[test]
fn range_is_a_value_bound_to_a_name_and_passed_as_iterable() {
    ok(
        "import Iterable from std.iter\nfn total(r: Iterable[int]) -> int {\n    return 0\n}\nr := 0..3\nx := total(0..3)\n",
    );
}

#[test]
fn range_struct_is_in_scope_with_no_import() {
    ok("r := 0..3\nfn f(q: Range) -> int {\n    return q.step\n}\n");
}

/// Each index is typed once: `xs[xs[xs[..i..]]]` costs one `index_value` entry per subscript, so
/// 24 levels cost at most twice 12 levels plus a constant. Typed twice per level it is 2^depth.
/// Counted, not timed (`no_new_rust_test_reads_a_wall_clock`).
#[test]
fn nested_subscripts_type_each_index_once() {
    let entries = |depth: usize| {
        let expr = format!("{}i{}", "xs[".repeat(depth), "]".repeat(depth));
        let src = format!("xs := [0]\ni := 0\nprint({expr})\n");
        let tokens = lexer::tokenize(&src).expect("lex should succeed");
        let module = parser::parse(tokens).expect("parse should succeed");
        let (res, entries) = check_counting_index_values(&module);
        assert!(res.is_ok(), "{depth} nested subscripts: {res:?}");
        entries
    };
    let (shallow, deep) = (entries(12), entries(24));
    assert!(
        deep <= 2 * shallow + 4,
        "12 nested subscripts made {shallow} index_value entries, 24 made {deep}"
    );
}

#[test]
fn a_literal_range_with_a_missing_bound_checks_like_a_value() {
    // `Range.iter` / `Range.len` in `std/prelude.chz` refuse a missing bound at run time, for a
    // literal and a value alike (`tests/operand_shape_grid.rs` runs the faults).
    ok("for i in ..5 {\n    print(i)\n}\n");
    ok("xs := [i for i in ..5]\n");
    ok("n := (5..).len()\n");
    ok("n := (..5).len()\n");
    ok("r := ..5\nxs := 3 in r\n");
    ok("for i in 2.. {\n    break\n}\n");
    ok("n := (2..5).len()\n");
}

#[test]
fn a_list_built_from_an_endless_literal_range_type_checks() {
    // No collector tests for a missing end (owner answer A): `List(5..)` runs until memory ends, as
    // `List(g())` does for an endless generator.
    ok("xs := List.from_iter(5..)\n");
}

#[test]
fn range_slice_and_range_index_on_one_type_is_a_declaration_error() {
    // TICKET-254 part A: a type takes a range as a slice or as a key, not both.
    rejects(
        "import Index, Slice from std.ops\nstruct Both(Slice[List[int]], Index[Range, str]) {\n    data: List[int]\n    fn slice(self, r: Range) -> List[int] {\n        return self.data[r]\n    }\n    fn index(self, k: Range) -> str {\n        return \"i\"\n    }\n}\nb := Both([1, 2, 3, 4])\nprint(b[1..3])\n",
        "a type takes a range as a slice or as a key, not both",
    );
}

#[test]
fn mutating_call_on_a_builtin_slice_temporary_warns() {
    // TICKET-254 part B.1: `g[0..2]` builds a fresh list, so the push changes a dropped copy.
    warns(
        "g := [[1], [2], [3]]\ng[0..2].push([9])\nprint(g)\n",
        "changes a temporary copy",
    );
}
