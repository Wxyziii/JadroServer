# Testing

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
python scripts/smoke.py
```

Set JADRO_TEST_OPENSSL to the OpenSSL executable if it is outside PATH. The smoke test creates fresh TLS material, runs the services on loopback, verifies enrollment, sampling, authorization, revocation and job execution after a Core restart, and checks SQLite. On Windows it also takes a short working-set and CPU measurement. Ubuntu staging still needs a longer resource measurement.
