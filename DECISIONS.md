# DECISIONS.md — Libro Book Keeping Engine (`bike`)

Concise project memory capturing architectural decisions and future ideas.
> **Rule:** Never add, edit, or remove entries in this file without confirming the exact wording with the project owner first.

## Key Decisions

* **Project identity & license:** Named *Libro Book Keeping Engine* (`bike`), CLI binary `libro`, licensed under MPL-2.0.
* **Accounting-only scope:** Strictly general accounting (repository, System of Record, regulatory validator) — not a full ERP or treasury suite.
* **Tech stack:** Rust workspace (`libro-core`, `libro-storage`, `libro-rules`, `libro-cli`) for single-binary distribution, extreme speed, and future PyO3/NAPI/WASM bindings.
* **Plain-filesystem storage (SoR):** Zero cloud/database dependencies; immutable framed canonical CBOR segments (`.seg` / `.pack`) with CRC32 + BLAKE3 hash-chain + local Ed25519 signatures.
* **Ephemeral local index:** `redb` ACID B-Tree index strictly local (never synced over network) and 100% rebuildable from CBOR segments.
* **Dual-layer distributed model:** Parallel local drafts (unnumbered) separated from atomic statutory sealing (`O_CREAT | O_EXCL` lockfile + `fsync` + `rename`) with gapless sequential numbering per book and fiscal year.
* **Multi-book native:** One `EconomicEvent` can project into parallel books (`Common` or `Specific(book_id)`) with independent numbering and hash chains.
* **Exact fixed-point arithmetic:** Zero `f32`/`f64` anywhere in money, balances, or FX rates; `i128` minor units + explicit `scale`, accepting exact decimal strings (`"100.50"`) or integer `amount_minor` on input.
* **Hybrid rule engine:** Declarative Chart of Accounts + compiled CEL expressions (~90% of rules) + fuel-metered sandboxed WASM plugins via `wasmi` (~10%).
* **Accountant-first CLI & MCP (*Porcelain vs. Plumbing*):** Daily commands use pure accounting vocabulary (`init`, `accounts`, `entry`, `pending`, `check`, `discard`, `approve`, `reverse`, `balance`, `ledger`, `journal`, `close`, `audit`) + native stdio MCP server; internals hidden under `libro advanced`.
* **English-only & modular code:** All code, docs, CLI text, and diagnostics in English; strict `[workspace.lints]`, zero `unsafe`/`unwrap` in production, and tests separated from source files.

## Future Ideas

* **Distributed sync (`libro sync`):** Git-style remotes over `file://`, `ssh://`, LAN/P2P, and offline `.bundle` files with automatic pull + re-validation + renumbering on concurrent seal conflicts.
* **Single multi-book batch `.seg`:** Emit `1 Event + 1 Entry + N SealRecords` in one `.seg` file for `Common` entries instead of one `.seg` per book.
* **Approval policies & multi-signer:** Separate agent draft keys from human controller Ed25519 sealing keys (human-in-the-loop approval flow).
* **Language bindings & UI:** Native Python (PyO3), Node (NAPI-RS), and browser WASM builds, plus a local web/TUI review interface for accountants.
* **Statutory exporters & adapters:** SAF-T, FEC, SII/Verifactu, XBRL, and bank/invoice importers (CAMT.053, Facturae, UBL, Factur-X).
* **SQL/BI projection:** Optional incremental SQLite or Parquet projection for ad-hoc analytical queries.
* **Richer `es-pgc-2026` pack:** Balance Sheet & P&L statement mappings plus a real WASM plugin for Spanish NIF/CIF validation.
