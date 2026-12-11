# Libro Book Keeping Engine (`bike`)

Open-source, local-first, distributed accounting repository, System of Record (SoR), and regulatory validator built in Rust for AI agents and accountants.

- **License:** MPL-2.0
- **Storage:** 100% plain filesystem — immutable canonical CBOR binary segments (`CRC32C` + `BLAKE3` hash-chain + `Ed25519` signatures) + ephemeral `redb` local index.
- **Multi-Book Native:** Project a single economic event into parallel books (e.g. `es-pgc-2026` + `ifrs-core`) with independent sequential numbering and hash chains.
- **Hybrid Rule Engine:** Declarative Chart of Accounts + compiled CEL expressions + sandboxed WASM plugins (`wasmi`).
- **Accountant-First CLI & MCP:** Pure accounting vocabulary (`init`, `entry add`, `pending`, `check`, `approve`, `reverse`, `balance`, `ledger`, `journal`, `close`, `audit`, `mcp`).

## Quick Start

```bash
cargo build --release
./target/release/libro init --standard es-pgc-2026 --book ifrs:ifrs-core --currency EUR
```

## Quality & Performance Gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release --example bench_throughput -- --count 10000 --check
```

## Integrating an accounting client

Use the `libro` Rust crate for client operations. Open a `LibroRepo`, pass an
`EntryPayload` to `libro::propose`, inspect `libro::check`, then call
`libro::approve` with the selected batch ID. Approval rechecks the kernel and
each target book's configured pack against the current ledger before publishing.
A rejected posting returns its validation report. Warnings are advisory.

Annual sequence numbers restart in each book. For example,
`libro reverse 12 --book pgc-es --fiscal-year 2025` reverses posting 12 of
2025 in that book. MCP's `reverse_entry` accepts the same reference as
`book`, `fiscal_year` and `seq_no`. The reversal is validated against the
period and balances of its own posting date.
