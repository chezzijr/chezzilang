#!/bin/sh
# Cargo starts every test program through this in CI (`CARGO_TARGET_*_RUNNER` in ci.yml). `cargo test`
# does not read `.config/nextest.toml`, which keeps the tests that need idle cores apart, and a GitHub
# machine has 4 cores: so the programs with a time limit that a busy machine breaks run one test at a
# time.
case "${1##*/}" in
cli-* | jit_parity-* | timing-*) export RUST_TEST_THREADS=1 ;;
esac
exec "$@"
