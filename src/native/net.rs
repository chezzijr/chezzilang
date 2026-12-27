//! The socket calls below `std._fd` (`fd.rs`), and `resolve`, the one native of `std.net`: TCP and
//! Unix sockets that do not block, and name lookups. None needs the VM.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Start a **non-blocking** TCP connect to `target`. The handshake is mostly still in flight
/// (`EINPROGRESS`), even on loopback: the caller parks the fiber on **writability** and then calls
/// [`finish_connect`] to read the result. The returned
/// stream is non-blocking, so a later `read`/`write` that would block also parks on the netpoller
/// rather than pinning a worker.
pub fn connect_nonblocking(target: std::net::SocketAddr) -> std::io::Result<TcpStream> {
    let domain = if target.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    match socket.connect(&SockAddr::from(target)) {
        Err(e) if e.raw_os_error() != Some(libc::EINPROGRESS) => Err(e),
        Ok(()) | Err(_) => Ok(socket.into()),
    }
}

/// Complete an in-progress non-blocking connect after the socket reported **writable**: `SO_ERROR` is
/// cleared (`None`) on a successful handshake, or carries the connection error (e.g. refused). Reading
/// it via `take_error` is the canonical "did the async connect succeed?" check.
pub fn finish_connect(stream: &TcpStream) -> std::io::Result<()> {
    match socket2::SockRef::from(stream).take_error()? {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

/// Resolve a `"host:port"` string to every socket address, in resolution order. The ONE resolver:
/// `listen` (tries each until one binds) and `std._fd.resolve` (`connect` tries each, a UDP
/// send picks the family the socket already is) read it.
pub fn resolve_addrs(addr: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    let addrs: Vec<std::net::SocketAddr> = addr.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no address resolved",
        ));
    }
    Ok(addrs)
}

/// P2 — `listen(addr, reuseaddr)`: an accepting socket that does not block. With
/// `reuseaddr`, SO_REUSEADDR is set **before** bind (the only place it can be), so a rebind over a
/// TIME_WAIT port succeeds.
pub fn listen_nonblocking(addr: &str, reuseaddr: bool) -> std::io::Result<TcpListener> {
    // Bind through `socket2` for BOTH settings: `std::net::TcpListener::bind` sets SO_REUSEADDR on
    // Unix by default, which would make `reuseaddr: false` indistinguishable from `true`. Setting
    // it EXPLICITLY (including clearing it) is what makes the flag mean what it says.
    //
    // Every resolved address is tried until one binds, as `TcpListener::bind` does: "localhost"
    // resolves to `::1` and `127.0.0.1` here, and a bind must land on the family the host has free
    // rather than fail on the first (the old `resolve(..).next()` lost that).
    let mut last: Option<std::io::Error> = None;
    for target in resolve_addrs(addr)? {
        match bind_listener(target, reuseaddr) {
            Ok(listener) => return Ok(listener),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "no address resolved")
    }))
}

/// One `bind(2)` for [`listen_nonblocking`]: the `socket2` socket, the option, the bind + listen.
fn bind_listener(target: std::net::SocketAddr, reuseaddr: bool) -> std::io::Result<TcpListener> {
    let domain = if target.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(reuseaddr)?;
    socket.bind(&SockAddr::from(target))?;
    socket.listen(128)?;
    let listener: TcpListener = socket.into();
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// P2 — connect a non-blocking Unix-domain stream to `path` (raw bytes). The caller owns the path:
/// nothing is removed on close.
pub fn connect_unix_nonblocking(path: &[u8]) -> std::io::Result<UnixStream> {
    let p = Path::new(std::ffi::OsStr::from_bytes(path));
    let stream = UnixStream::connect(p)?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

/// P2 — bind + listen on a non-blocking Unix-domain stream at `path` (raw bytes). The caller owns
/// the path: an existing socket file is NOT removed, so a second bind is the OS's EADDRINUSE.
pub fn listen_unix_nonblocking(path: &[u8]) -> std::io::Result<UnixListener> {
    let p = Path::new(std::ffi::OsStr::from_bytes(path));
    let listener = UnixListener::bind(p)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// P2 — `resolve(host)`: getaddrinfo, deduped numeric addresses in resolution order.
pub fn resolve_host(host: &str) -> std::io::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for addr in (host, 0u16).to_socket_addrs()? {
        let ip = addr.ip().to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    Ok(out)
}

/// `resolve(host)` — getaddrinfo, deduped numeric addresses. An empty result is a recoverable `!e`.
fn resolve_member(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "resolve", 1)?;
    let host = h.arg_str(0)?;
    match resolve_host(&host) {
        Ok(xs) if !xs.is_empty() => Ok(NativeRet::Ok(Box::new(NativeRet::List(
            xs.into_iter().map(NativeRet::Str).collect(),
        )))),
        Ok(_) => Ok(NativeRet::Err(format!("no address resolved for {host}"))),
        Err(e) => Ok(NativeRet::Err(format!("{host}: {e}"))),
    }
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[("resolve", resolve_member, Kind::Blocking)];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    /// `listen_nonblocking` binds and leaves the listener non-blocking (an idle `accept` returns
    /// `WouldBlock` rather than blocking — the property the netpoller relies on).
    #[test]
    fn listen_binds_non_blocking() {
        let listener = listen_nonblocking("127.0.0.1:0", false).unwrap();
        // No pending connection ⇒ a non-blocking accept must return WouldBlock immediately.
        match listener.accept() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => panic!("expected WouldBlock on an idle non-blocking accept, got {other:?}"),
        }
    }

    /// `connect_nonblocking` reaches a live listener and yields a non-blocking stream that, once the
    /// handshake settles (immediately or after `finish_connect`), is connected — and silent-peer reads
    /// would-block rather than blocking.
    #[test]
    fn connect_reaches_a_live_listener() {
        let listener = listen_nonblocking("127.0.0.1:0", false).unwrap();
        let addr = listener.local_addr().unwrap();
        let stream = connect_nonblocking(addr).unwrap();
        wait_connected(&stream);
        finish_connect(&stream).expect("loopback handshake succeeds");
        assert!(
            stream.peer_addr().is_ok(),
            "stream is connected after the handshake settles"
        );
        // A non-blocking read on a connected-but-silent peer returns WouldBlock, not 0/blocked.
        let mut buf = [0u8; 1];
        match std::io::Read::read(&mut (&stream), &mut buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => panic!("expected WouldBlock reading a silent peer, got {other:?}"),
        }
    }

    /// The async-connect error path: connecting to a port with no listener completes (via writability)
    /// with `finish_connect` reporting the refusal — not a hang, not a panic.
    #[test]
    fn connect_to_dead_port_reports_refused() {
        // Bind then drop to obtain a port nothing is listening on.
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let stream = connect_nonblocking(dead).unwrap();
        // Poll the SO_ERROR until the handshake settles; loopback refusal settles within the budget.
        let mut settled: Option<std::io::Result<()>> = None;
        for _ in 0..500 {
            match finish_connect(&stream) {
                Ok(()) if stream.peer_addr().is_ok() => {
                    settled = Some(Ok(()));
                    break;
                }
                Ok(()) => {} // not settled yet (SO_ERROR still clear, not yet connected)
                Err(e) => {
                    settled = Some(Err(e));
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        match settled {
            Some(Err(_)) => {} // expected: connection refused
            other => panic!("expected a connection error on a dead port, got {other:?}"),
        }
    }

    /// A bad address is a clean error, not a panic.
    #[test]
    fn bad_address_errors() {
        assert!(listen_nonblocking("not-an-address", false).is_err());
        assert!(resolve_addrs("not-an-address").is_err());
    }

    /// P2 — `resolve_host("localhost")` yields numeric loopback addresses, deduped.
    #[test]
    fn resolve_localhost_includes_loopback() {
        let xs = resolve_host("localhost").unwrap();
        assert!(!xs.is_empty(), "resolve(localhost) is empty");
        assert!(
            xs.iter().any(|a| a == "127.0.0.1" || a == "::1"),
            "resolve(localhost) = {xs:?}"
        );
        let mut deduped = xs.clone();
        deduped.dedup();
        assert_eq!(deduped, xs, "resolve_host returned a duplicate address");
    }

    /// P2 review R1 — the ONE resolver: `resolve_addrs` yields every address in order. With
    /// the v6 twin of a port held, the multi-entry list is what lets `listen` fall back to the free family.
    #[test]
    fn listen_falls_back_to_a_free_address_of_the_name() {
        let xs = resolve_addrs("localhost:0").expect("resolve localhost");
        assert!(!xs.is_empty());
        // Hold the v6 twin of an ephemeral port, leaving its v4 twin free.
        let Ok(v6) = listen_nonblocking("[::1]:0", false) else {
            return; // no IPv6 loopback on this host
        };
        let port = v6.local_addr().unwrap().port();
        let l = listen_nonblocking(&format!("localhost:{port}"), false)
            .expect("a free family address must bind");
        assert_eq!(l.local_addr().unwrap().port(), port);
    }

    /// P2 — a Unix listener + connect on a temp path, both non-blocking, and the second bind on the
    /// live path is the OS's EADDRINUSE (the caller owns the path).
    #[test]
    fn unix_listen_and_connect_are_nonblocking() {
        let path =
            std::env::temp_dir().join(format!("chezzi_net_unix_{}.sock", std::process::id()));
        let raw = path.as_os_str().as_bytes();
        let listener = listen_unix_nonblocking(raw).expect("bind a fresh path");
        match listener.accept() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => panic!("expected WouldBlock on an idle unix accept, got {other:?}"),
        }
        let _stream = connect_unix_nonblocking(raw).expect("connect the live path");
        let (accepted, _) = listener.accept().expect("the pending connection");
        accepted.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 1];
        match std::io::Read::read(&mut (&accepted), &mut buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => panic!("expected WouldBlock reading a silent unix peer, got {other:?}"),
        }
        assert!(
            listen_unix_nonblocking(raw).is_err(),
            "second bind on a live path"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Spin until a non-blocking connect completes (its peer address becomes available). Loopback
    /// settles in microseconds; the budget only guards against a broken handshake.
    fn wait_connected(stream: &TcpStream) {
        for _ in 0..500 {
            if stream.peer_addr().is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("non-blocking connect did not complete within budget");
    }
}
