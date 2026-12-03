# Pinned timezone resources

These are runtime inputs for Rust Domain time conversion, separate from Rust source and test fixtures.

- `2026.3/` contains the exact TZif bytes from Python `tzdata==2026.3` (IANA `2026c`).
- [dataset.json](2026.3/dataset.json) records upstream package provenance and each zone file checksum.
- The upstream notices are in [LICENSE-0](2026.3/LICENSE-0) and [LICENSE-1](2026.3/LICENSE-1).
- [tzdb_rules.rs](../../tzdb_rules.rs) embeds these resources at compile time; no host timezone database is consulted.

Keep the resource bytes unchanged within a version. For upgrades, use the [Kernel development guide](../../../../../docs/rust-kernel-development.md) and compare the resources and checksums with the recorded upstream dataset. Domain unit tests run through the [repository test entry](../../../../../scripts/unit_tests.py).
