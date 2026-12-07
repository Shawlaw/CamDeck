# CamDeck Fork

This repository is an **independent fork** of [lovemelong1/CamDeck](https://github.com/lovemelong1/CamDeck).
Upstream history, copyright notices and the MIT license are preserved.

- Product name (provisional): **CamDeck Fork**, independent application identifier.
- Status: **under construction**. The implementation of this fork is a Rust + Tauri 2
  desktop rewrite; it is *not* a working build yet and it does **not** claim feature
  parity with upstream.
- Porting baseline: upstream release `v0.4.4` (`8c5312809f805c6e5caa08323ac07c88eaab0b14`).
  See [docs/fork/BASELINE.md](docs/fork/BASELINE.md) and `tools.lock.toml`.
- Engineering rules: [AGENTS.md](AGENTS.md).

Building, packaging and release instructions will be documented once parity for the
mandatory feature matrix has been demonstrated. No binaries are published from this
fork without an explicit owner-authorized release.

## Upstream documentation

The original project documentation (install guides, supported devices, NAS/Docker
edition, macOS build notes) is still present and describes the **upstream** product,
not this fork. Treat it as reference material for the port.
