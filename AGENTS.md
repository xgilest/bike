# AGENTS.md — Libro Book Keeping Engine (`bike`)

Engineering style guide, architecture rules, and Rust best practices for contributors and AI agents working on this repository. Grounded in modern high-craft Rust OSS conventions (`ruff`/`uv`, `zed`, `ripgrep`, `tokio`) and the rigor required for an auditable accounting *System of Record*.

---

## 1. Mandatory Quality Gates

Before finishing any task or PR, **all** of the following commands must pass with zero errors and zero warnings:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## 2. English-Only Repository Policy

`bike` is an open-source project with international scope. **Always use clear, idiomatic English** across the entire repository:

* **Code:** all identifiers, types, functions, module names, and inline/doc comments.
* **User-facing text:** CLI help text, output messages, error messages, and rule diagnostics/hints (statutory jurisdiction names such as "Plan General de Contabilidad (Spain)" or official tax form references like "Modelo 347" may be cited in English prose).
* **Documentation & commits:** `README.md`, `AGENTS.md`, RFCs, pack metadata, and commit messages.

---

## 3. Modular Architecture & Readability

Keep the codebase **modular, small, and easy to read top-to-bottom**:

* **Single responsibility per file:** keep each module focused on one domain concept (target guideline: **< 300–400 lines per file**). When a file grows beyond that, split it into cohesive submodules (e.g. `money.rs`, `entry.rs`, `seal.rs`, `frame.rs`, `index.rs`, `audit.rs`).
* **Modern Rust module layout (Edition 2024):** prefer sibling files (`foo.rs` + `foo/bar.rs`) instead of proliferating `mod.rs` files.
* **Clean facade (`lib.rs`) & thin binary (`main.rs`):**
  * `lib.rs` declares modules and re-exports the intentional public API (`pub use ...`).
  * `main.rs` only parses CLI arguments and delegates to command modules; keep business logic out of `main.rs`.
* **Minimal visibility:** private by default; use `pub(crate)` for intra-crate sharing and `pub` only for intentional public API boundaries.
* **Strict layer boundaries:**
  * `libro-core`: pure domain types, exact arithmetic, canonical CBOR serialization, and double-entry kernel validation (zero disk/network I/O).
  * `libro-storage`: 100% plain-filesystem persistence (framed CBOR segments, atomic lockfiles, `redb` index, cryptographic audit).
  * `libro-rules`: *Jurisdiction Pack* loading, compiled CEL evaluation, and sandboxed WASM execution.
  * `libro-cli`: accountant-friendly CLI (*Porcelain*), low-level maintenance (`advanced`), and native MCP server.

---

## 4. Tests Separated from Source Code

Keep production source files clean and free of large inline test blocks:

* **Integration tests (black-box — preferred):** live in `crates/<crate>/tests/*.rs`, exercising only the public API as an external consumer would. Shared helpers belong in `crates/<crate>/tests/common/mod.rs`.
* **Unit tests (when testing private internals):** do **not** append large inline `#[cfg(test)] mod tests { ... }` blocks to production files. Place them in a sibling file linked via `#[path]`:
  ```rust
  #[cfg(test)]
  #[path = "frame_tests.rs"]
  mod tests;
  ```
* **Deterministic & isolated:** never depend on the current working directory or leave artifacts behind; use unique temporary directories (`std::env::temp_dir()`) and clean them up.
* **Regression coverage:** every new regulatory rule, accounting invariant, or bug fix must include a test that fails before the change and passes after.

---

## 5. Modern Rust Best Practices

### Safety & Error Handling
* **`unsafe_code = "forbid"`:** no `unsafe` code anywhere in the workspace.
* **Zero `unwrap()`, `expect()`, or `panic!()` in production code:** propagate errors with `?`. Permitted only in tests.
* **Typed errors in libraries (`thiserror`), rich context in the binary (`anyhow`):**
  * `libro-core`, `libro-storage`, and `libro-rules` return explicit, semantic error enums.
  * `libro-cli` uses `anyhow::Result` with clear, human-readable `.context(...)` messages.

### Performance & Ownership
* **Borrow before cloning:** accept `&str`, `&Path`, and `&[T]` in function signatures; avoid `.clone()` in hot paths (validation, indexing, frame decoding).
* **Minimize allocations** inside validation and binary segment decoding loops.
* **Strong domain types:** encode invariants in the type system (`Money`, `Side`, `BookScope`, `Severity`) rather than raw strings or magic tuples.

### Centralized Lints (`[workspace.lints]`)
* Every member crate inherits workspace lints via `[lints] workspace = true` in its `Cargo.toml`.
* Any localized `#[allow(...)]` must include a brief comment explaining why it is necessary.

### Documentation
* Document public types and functions with `///` explaining **invariants, contracts, and "why"** rather than restating the identifier name.

---

## 6. Accounting Domain Invariants (SoR)

These rules are **non-negotiable** in `bike`:

1. **Zero floating-point (`f32`/`f64`) for money, balances, or exchange rates:** always use exact fixed-point integer arithmetic (`i128` minor units + explicit `scale`) and checked operations (`checked_add` / `checked_sub`) against silent overflow.
2. **Full cryptographic determinism:** always use `BTreeMap` and `BTreeSet` (never `HashMap`/`HashSet`) in any structure serialized to canonical CBOR or hashed with BLAKE3.
3. **Crash-safe I/O:** never overwrite *System of Record* files in place. Always write to a temporary file, call `fsync`, and publish via atomic `rename()`.
4. **Zero cloud dependencies in core:** the engine must operate strictly on any standard filesystem (POSIX / Windows / NAS).
5. **Accountant vocabulary in the CLI (*Porcelain vs. Plumbing*):** daily commands must not expose version-control jargon (branches, hashes, packfiles); low-level operations belong under `libro advanced`.

---

## 7. Project Memory (`DECISIONS.md`)

`DECISIONS.md` records concise one-line architectural decisions and future ideas. **Never write to or modify `DECISIONS.md` without first proposing the exact changes and getting explicit confirmation from the user.**
