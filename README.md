<div align="center">

<h1>bdk_turso</h1>

<p>Async <a href="https://turso.tech/">Turso</a> persistence for <a href="https://docs.rs/bdk_wallet">bdk_wallet</a>.</p>

<p>
<a href="https://crates.io/crates/bdk_turso"><img src="https://img.shields.io/crates/v/bdk_turso.svg" alt="Crate Info"></a>
<a href="https://docs.rs/bdk_turso"><img src="https://img.shields.io/badge/docs.rs-bdk_turso-green" alt="API Docs"></a>
<a href="https://github.com/emma31-dev/bdk_turso/actions?query=workflow:CI"><img src="https://github.com/emma31-dev/bdk_turso/workflows/CI/badge.svg" alt="CI Status"></a>
<a href="https://codecov.io/gh/emma31-dev/bdk_turso"><img src="https://codecov.io/gh/emma31-dev/bdk_turso/branch/main/graph/badge.svg" alt="Coverage"></a>
<img src="https://img.shields.io/badge/MSRV-1.88.0-blue.svg" alt="MSRV 1.88.0">
<a href="#license"><img src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg" alt="MIT or Apache-2.0 Licensed"></a>
</p>

</div>

## What is bdk_turso?

`bdk_turso` stores `bdk_wallet` state in Turso, an in-process, SQLite-compatible database written in Rust. It implements BDK's async `AsyncWalletPersister` and the blocking `WalletPersister`, so wallets persist without a separate database server or changes to `bdk_wallet`.

The project is early-stage and experimental; its API may change. It was built in response to a request for Turso support in `bdk_wallet`.

## Why Turso?

Turso is async-first, so `bdk_turso` implements async persistence natively instead of wrapping blocking calls. Its SQLite compatibility keeps unencrypted database files readable by `bdk_sqlite`, and reproducible comparisons with `bdk_sqlite` and `bdk_redb` are published in [BENCHMARK.md](BENCHMARK.md).

## Installation

Requires Rust 1.88.0 or newer and an async runtime. The `turso` dependency compiles from source; no database server is needed.

```sh
cargo add bdk_turso                   # wallet persistence (default)
cargo add bdk_turso --features psbt   # plus encrypted PSBT storage
cargo add bdk_turso --features remote # Turso Cloud sync
```

## Quick start

```rust,no_run
use bdk_turso::Store;
use bdk_wallet::{bitcoin::Network, KeychainKind, Wallet};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = Store::new("wallet.sqlite").await?;
    store.migrate().await?;

    let mut wallet = match Wallet::load()
        .descriptor(KeychainKind::External, Some("wpkh(...)"))
        .descriptor(KeychainKind::Internal, Some("wpkh(...)"))
        .check_network(Network::Regtest)
        .load_wallet_async(&mut store)
        .await?
    {
        Some(wallet) => wallet,
        None => Wallet::create("wpkh(...)", "wpkh(...)")
            .network(Network::Regtest)
            .create_wallet_async(&mut store)
            .await?,
    };

    wallet.persist_async(&mut store).await?;
    Ok(())
}
```

Replace the descriptor placeholders with valid descriptors. See the [detailed crate README](README.crate.md) for blocking persistence, encryption, remote sync, PSBT rules, transaction behavior, and wipe semantics.

## Features

| Feature | Default | Description |
| --- | --- | --- |
| `wallet` | Yes | Wallet tables and the async `AsyncWalletPersister`. |
| `blocking` | With `wallet` | The blocking `WalletPersister` implementation. |
| `psbt` | No | Encrypted PSBT storage, independent of `wallet`. |
| `remote` | No | Turso Cloud sync with a local cache. |

## Documentation

- [Detailed crate README](README.crate.md) — full reference for features, options, encryption, remote sync, PSBT, and wiping.
- [API documentation](https://docs.rs/bdk_turso)
- [Changelog](CHANGELOG.md)
- [Benchmarks](BENCHMARK.md)
- [Security policy](SECURITY.md)
- [Contributing](CONTRIBUTING.md)

## Important warnings

- PSBT persistence requires local at-rest encryption; unencrypted and remote stores are rejected.
- `Store::wipe()` is a logical delete, not a secure erase.
- Do not call `bdk_sqlite::Store::migrate()` on a `bdk_turso` database; it can erase existing wallet state.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache License, Version 2.0](LICENSE-APACHE), at your option.
