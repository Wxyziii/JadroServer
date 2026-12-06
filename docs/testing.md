# Testing

```sh
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked --release
python scripts/smoke.py
```

Set JADRO_TEST_OPENSSL to the OpenSSL executable if it is outside PATH. The smoke test creates fresh TLS material, runs the services on loopback, verifies enrollment, sampling, authorization, revocation and job execution after a Core restart, and checks SQLite. On Windows it also takes a short working-set and CPU measurement. Ubuntu staging still needs a longer resource measurement.

## Local frontend development

Build release binaries, then run `python scripts/dev.py`. It starts both services on loopback, enrolls an Agent, and creates a test operator with diagnostics access. It prints the location of a private JSON file containing the HTTPS URL, CA path and test credentials. Trust that CA only for the disposable development environment. Ctrl+C stops the processes and removes the temporary data directory. Pass a release binary directory as the first argument to use binaries built elsewhere.

The Ubuntu push workflow validates systemd staging, a selective Restic backup to a mounted disposable filesystem image, a restored live SQLite snapshot and release activation. The test collects combined RSS and CPU time from the staged systemd processes.

The SMART collector has an independent parser check with python -m unittest discover -s scripts -p test_smart.py. Hardware metrics require a compatible local drive and controller. CI fixtures exercise parsing without reporting hardware measurements.
