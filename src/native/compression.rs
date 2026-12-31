//! `std.compression` — one-shot gzip / zlib / raw DEFLATE (RFC 1952 / 1950 / 1951).
//!
//! The compressors are infallible: the sink is a `Vec`, whose `Write` impl cannot fail. The
//! decompressors are `T!E` because a corrupt or truncated stream must be a recoverable error, never
//! a panic. gzip and zlib verify a checksum (CRC-32 / Adler-32); raw DEFLATE has none, so for that
//! format only truncation is a reliable corruption signal.
//!
//! Every decoder is capped at [`MAX_DECOMPRESSED`] bytes. A tiny compressed "bomb" must not be able
//! to allocate without bound: the cap is checked while reading, before the buffer can grow past it.
//! There is no streaming handle; a caller with a file uses `io.read_bytes` / `io.write_bytes`.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args, result_of};
use std::io::{Read, Write};

/// The most bytes one decompression may produce. 256 MiB is far above a normal payload and far
/// below the point where a compression bomb exhausts a host.
const MAX_DECOMPRESSED: usize = 256 << 20;

/// The `finish` every flate2 write encoder shares; the `Write` trait alone does not expose it, so
/// this is what lets ONE helper drive all three formats.
trait FinishEncoder: Write {
    fn finish_encoder(self) -> std::io::Result<Vec<u8>>;
}

impl FinishEncoder for flate2::write::GzEncoder<Vec<u8>> {
    fn finish_encoder(self) -> std::io::Result<Vec<u8>> {
        self.finish()
    }
}

impl FinishEncoder for flate2::write::ZlibEncoder<Vec<u8>> {
    fn finish_encoder(self) -> std::io::Result<Vec<u8>> {
        self.finish()
    }
}

impl FinishEncoder for flate2::write::DeflateEncoder<Vec<u8>> {
    fn finish_encoder(self) -> std::io::Result<Vec<u8>> {
        self.finish()
    }
}

/// Compress into a `Vec`, which cannot fail; the panic messages name the format if that invariant
/// is ever broken by a future sink.
fn compress_with<E: FinishEncoder>(name: &str, enc: E, data: &[u8]) -> Vec<u8> {
    let mut enc = enc;
    enc.write_all(data)
        .unwrap_or_else(|e| panic!("{name}: writing to a Vec failed: {e}"));
    enc.finish_encoder()
        .unwrap_or_else(|e| panic!("{name}: finishing into a Vec failed: {e}"))
}

/// Read a whole stream through a cap. `limit + 1` bytes are allowed so an over-cap stream is
/// DETECTED (`out.len() > limit`) instead of silently truncated.
fn decompress_with<D: Read>(name: &str, dec: D, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    dec.take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("{name}: {e}"))?;
    if out.len() > limit {
        return Err(format!("{name}: output exceeds the {limit}-byte cap"));
    }
    Ok(out)
}

/// `gzip(data)` — gzip (RFC 1952) compression at the default level.
fn gzip(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "gzip", 1)?;
    let data = h.arg_bytes(0)?;
    let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    Ok(NativeRet::Bytes(compress_with("gzip", enc, &data)))
}

/// `gunzip(data)` — decompress a gzip stream, decoding every concatenated member and verifying each
/// member's CRC-32 and length. Trailing bytes that are not a member are an error.
fn gunzip(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "gunzip", 1)?;
    let data = h.arg_bytes(0)?;
    let dec = flate2::read::MultiGzDecoder::new(&data[..]);
    Ok(result_of(
        decompress_with("gunzip", dec, MAX_DECOMPRESSED),
        NativeRet::Bytes,
    ))
}

/// `zlib(data)` — zlib (RFC 1950) compression at the default level.
fn zlib(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "zlib", 1)?;
    let data = h.arg_bytes(0)?;
    let enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    Ok(NativeRet::Bytes(compress_with("zlib", enc, &data)))
}

/// `unzlib(data)` — decompress one zlib stream, verifying its Adler-32.
fn unzlib(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "unzlib", 1)?;
    let data = h.arg_bytes(0)?;
    let dec = flate2::read::ZlibDecoder::new(&data[..]);
    Ok(result_of(
        decompress_with("unzlib", dec, MAX_DECOMPRESSED),
        NativeRet::Bytes,
    ))
}

/// `deflate(data)` — raw DEFLATE (RFC 1951) compression at the default level.
fn deflate(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "deflate", 1)?;
    let data = h.arg_bytes(0)?;
    let enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    Ok(NativeRet::Bytes(compress_with("deflate", enc, &data)))
}

/// `inflate(data)` — decompress raw DEFLATE. It has no checksum: a flipped byte can decode to
/// different bytes, so only a truncated stream is a reliable `!e`.
fn inflate(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "inflate", 1)?;
    let data = h.arg_bytes(0)?;
    let dec = flate2::read::DeflateDecoder::new(&data[..]);
    Ok(result_of(
        decompress_with("inflate", dec, MAX_DECOMPRESSED),
        NativeRet::Bytes,
    ))
}

/// Callable members. `(name, fn, kind)`. Each is the raw-byte native under the public function of
/// `std/compression.chz`, whose name (no `_`) the error messages carry.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("_gzip", gzip, Kind::Inline),
    ("_gunzip", gunzip, Kind::Inline),
    ("_zlib", zlib, Kind::Inline),
    ("_unzlib", unzlib, Kind::Inline),
    ("_deflate", deflate, Kind::Inline),
    ("_inflate", inflate, Kind::Inline),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct BytesHost {
        bytes: Vec<Vec<u8>>,
    }

    impl Host for BytesHost {
        fn arg_count(&self) -> usize {
            self.bytes.len()
        }
        fn arg_int(&mut self, _i: usize) -> Result<i64, HostError> {
            Err(HostError {
                message: "no int args".into(),
            })
        }
        fn arg_float(&mut self, _i: usize) -> Result<f64, HostError> {
            Err(HostError {
                message: "no float args".into(),
            })
        }
        fn arg_is_int(&self, _i: usize) -> bool {
            false
        }
        fn arg_str(&mut self, _i: usize) -> Result<String, HostError> {
            Err(HostError {
                message: "no str args".into(),
            })
        }
        fn arg_bytes(&mut self, i: usize) -> Result<Vec<u8>, HostError> {
            self.bytes.get(i).cloned().ok_or(HostError {
                message: "missing bytes arg".into(),
            })
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, _s: &str) {}
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(None)
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    fn call(f: NativeFn, data: &[u8]) -> Result<NativeRet, HostError> {
        f(&mut BytesHost {
            bytes: vec![data.to_vec()],
        })
    }

    fn compress(f: NativeFn, data: &[u8]) -> Vec<u8> {
        match call(f, data).unwrap() {
            NativeRet::Bytes(b) => b,
            other => panic!("expected Bytes, got {other:?}"),
        }
    }

    fn decompress(f: NativeFn, data: &[u8]) -> Result<Vec<u8>, String> {
        match call(f, data).unwrap() {
            NativeRet::Ok(inner) => match *inner {
                NativeRet::Bytes(b) => Ok(b),
                other => panic!("expected Bytes, got {other:?}"),
            },
            NativeRet::Err(msg) => Err(msg),
            other => panic!("expected a Result, got {other:?}"),
        }
    }

    fn unhex(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2), "odd hex length");
        s.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    /// Streams produced by CPython 3.14's `gzip.compress(..., mtime=0)`, `zlib.compress` and a raw
    /// `zlib.compressobj(wbits=-15)`. Decoding them proves interop, not just self-round-trip.
    #[test]
    fn known_external_streams_decode() {
        let payload = b"hello, compression";
        let gz =
            unhex("1f8b08000000000002ffcb48cdc9c9d75148cecf2d284a2d2ececccf03004beb276112000000");
        let zl = unhex("789ccb48cdc9c9d75148cecf2d284a2d2ececccf030040f30713");
        let df = unhex("cb48cdc9c9d75148cecf2d284a2d2ececccf0300");
        assert_eq!(decompress(gunzip, &gz).unwrap(), payload);
        assert_eq!(decompress(unzlib, &zl).unwrap(), payload);
        assert_eq!(decompress(inflate, &df).unwrap(), payload);
    }

    #[test]
    fn round_trips_empty_text_and_every_byte() {
        let all: Vec<u8> = (0..=255).collect();
        for payload in [b"".as_slice(), b"the quick brown fox", all.as_slice()] {
            let gz = compress(gzip, payload);
            assert_eq!(decompress(gunzip, &gz).unwrap(), payload);
            let zl = compress(zlib, payload);
            assert_eq!(decompress(unzlib, &zl).unwrap(), payload);
            let df = compress(deflate, payload);
            assert_eq!(decompress(inflate, &df).unwrap(), payload);
        }
    }

    /// RFC 1952 allows a file to be a series of members; the decoder must return all of them, and
    /// bytes after the last member that are not another member must be an error (CPython and Go
    /// both do this).
    #[test]
    fn concatenated_members_decode_and_trailing_garbage_errors() {
        let a = compress(gzip, b"AAAA");
        let b = compress(gzip, b"BBBB");
        let mut both = a.clone();
        both.extend_from_slice(&b);
        assert_eq!(decompress(gunzip, &both).unwrap(), b"AAAABBBB");

        let mut garbage = a;
        garbage.extend_from_slice(b"not a gzip member");
        assert!(decompress(gunzip, &garbage).is_err());
    }

    /// Drive the PUBLIC wrapper, so a change to the `MAX_DECOMPRESSED` argument it passes (for
    /// example `usize::MAX`) cannot leave the suite green. The payload is zeros, so the compressed
    /// stream is tiny and only the 256 MiB expansion is expensive.
    #[test]
    fn public_gunzip_enforces_the_cap() {
        let payload = vec![0u8; MAX_DECOMPRESSED + 1];
        let gz = compress(gzip, &payload);
        let err = decompress(gunzip, &gz).unwrap_err();
        assert_eq!(
            err,
            format!("gunzip: output exceeds the {MAX_DECOMPRESSED}-byte cap")
        );
    }

    #[test]
    fn corrupt_and_truncated_streams_are_errors() {
        let payload = b"a payload long enough to have a body";
        let gz = compress(gzip, payload);
        // A flipped byte in the deflate body breaks the gzip CRC-32.
        let mut bad = gz.clone();
        bad[12] ^= 0xff;
        assert!(decompress(gunzip, &bad).is_err());
        // A truncated member (header + part of the body) is an error, not a short success.
        assert!(decompress(gunzip, &gz[..gz.len() / 2]).is_err());

        let zl = compress(zlib, payload);
        assert!(decompress(unzlib, &zl[..zl.len() - 1]).is_err());
        // The zlib Adler-32 catches a flipped body byte.
        let mut bad = zl.clone();
        bad[12] ^= 0xff;
        assert!(decompress(unzlib, &bad).is_err());

        let df = compress(deflate, payload);
        assert!(decompress(inflate, &df[..df.len() - 1]).is_err());

        // A stream in the wrong container is an error, not a panic.
        assert!(decompress(gunzip, &zl).is_err());
        assert!(decompress(unzlib, &gz).is_err());
        assert!(decompress(inflate, &gz).is_err());
    }

    /// The cap is enforced while reading, before the buffer can grow past it. A tiny limit makes
    /// the test cheap; the public wrappers pass [`MAX_DECOMPRESSED`].
    #[test]
    fn output_cap_is_enforced() {
        let payload = [7u8; 1000];
        let gz = compress(gzip, &payload);
        let dec = flate2::read::GzDecoder::new(&gz[..]);
        let err = decompress_with("gunzip", dec, 100).unwrap_err();
        assert_eq!(err, "gunzip: output exceeds the 100-byte cap");
        // Exactly at the limit is allowed.
        let dec = flate2::read::GzDecoder::new(&gz[..]);
        assert_eq!(decompress_with("gunzip", dec, 1000).unwrap(), payload);
    }
}
