#!/bin/sh
# Cargo starts every test program through this in CI (`CARGO_TARGET_*_RUNNER` in ci.yml). `cargo test`
# does not read `.config/nextest.toml`, whose `timing` group keeps the tests that need idle cores
# apart, and a GitHub machine has 4 cores: so `tests/programs/timing.rs` runs one test at a time.
case "${1##*/}" in
timing-*) export RUST_TEST_THREADS=1 ;;
esac
exec "$@"
