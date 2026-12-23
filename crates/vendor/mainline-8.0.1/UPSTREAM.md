# Mainline 8.0.1

This directory contains the library sources, manifest, README and MIT license from the [mainline 8.0.1 crate release](https://crates.io/crates/mainline/8.0.1). The archive SHA-256 is `43e632c9dd114af78fdccb1169f01b89ccc10590df11e55f07cc56c857537de6`. Its `.cargo_vcs_info.json` identifies upstream commit `f362949c731158112d6e0b4b0a25ecf059bee490`.

Kilogram uses this local dependency with `async`, and disables default features. The local adapter adds optional isolated loopback configuration that requires an explicit bind, bootstrap endpoints and a bounded immutable list of permitted endpoints. The socket checks every datagram destination, including learned addresses and replies, before sending. Requests denied by this policy do not occupy inflight entries. Logs omit packet contents and mutable-record subjects. The ordinary non-isolated configuration remains available for an explicit application opt-in. The patch leaves BEP 44 signatures, validation and serialization in the upstream implementation.

Build with the root workspace lockfile. See [LICENSE](LICENSE) for the upstream copyright and license.
