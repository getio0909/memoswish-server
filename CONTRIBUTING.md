# Contributing to Memoswish Server

> **Read-only mirror:** `getio0909/memoswish-server` is a read-only mirror synced from the canonical repository [**getio0909/memoswish**](https://github.com/getio0909/memoswish). Do not open issues or pull requests in this repository—changes made directly here are overwritten on sync.

Submit all bug reports, feature requests, discussions of changes, and pull requests in the canonical repository:

- Issues: <https://github.com/getio0909/memoswish/issues>
- Pull requests and full contributor guide: <https://github.com/getio0909/memoswish/blob/main/CONTRIBUTING.md>
- Private security reports: [SECURITY.md](SECURITY.md) (<https://github.com/getio0909/memoswish/security/advisories/new>)

Follow the [Code of Conduct](CODE_OF_CONDUCT.md) in all issues and reviews. See [SUPPORT.md](SUPPORT.md) and [MAINTAINERS.md](MAINTAINERS.md) for maintenance scope.

## Local server checks (mirror checkout)

The commands below verify the server tree locally. Make actual code changes and open pull requests against [`getio0909/memoswish`](https://github.com/getio0909/memoswish), where server, app, and wire-contract changes are reviewed together.

- Keep HTTP and MCP transports behind the shared application interfaces, and depend on the traits in `memoswish-core` for storage and external services. Add paired SQLite and PostgreSQL migrations and preserve existing migrations.
- Run `make server-check` for formatting, Clippy, and unit tests. CI runs `make server-lint` and `make server-test` separately on Rust 1.100.0.
- Run `cargo +1.88.0 check --locked --workspace --all-targets` from `server/` to verify the minimum supported Rust version.
- Run `make supply-chain-check` to validate the exception ledger and locked dependencies.
- Run `make server-integration` from a Git checkout with a commit at `HEAD`. Set `MEMOSWISH_TEST_POSTGRES_URL` to a disposable PostgreSQL database whose user can create databases and `MEMOSWISH_TEST_REDIS_URL` to a dedicated Redis instance on `127.0.0.1` on a port other than `6379`. The suite creates and removes database fixtures in that PostgreSQL instance and flushes the dedicated Redis instance's script cache. CI uses PostgreSQL 17 and Redis 7, plus `espeak-ng`, PostgreSQL client tools, `sqlite3`, Node.js 24, Git, GNU coreutils, `binutils`, and `flock`. Run one integration suite at a time against those services.

## Releases and verification (maintainer reference)

GitHub Releases on `getio0909/memoswish-server` remain the download location for Linux server tarballs and container image release documentation.

### Verifying a downloaded release

Download both archives, the daemon SBOM, and `SHA256SUMS` from the same GitHub Release. Run `gh attestation verify SHA256SUMS --repo getio0909/memoswish-server`, then `sha256sum -c SHA256SUMS`. You can verify either tarball directly with the same `gh attestation verify` command. The release notes give the exact image digest for `gh attestation verify oci://ghcr.io/getio0909/memoswish-server@sha256:… --repo getio0909/memoswish-server` and for pulling the verified index. Its native images carry BuildKit SBOM and provenance attestations. The downloadable CycloneDX document covers the daemon's Cargo dependencies across targets.

The Sigstore provenance bundle is attached to the release. To verify a downloaded file against that bundle, add `--bundle memoswishd-<version>.sigstore.json` to the file's verification command.

### Maintainer release workflow

Run the **Server release** workflow manually to build both native Linux archives, the CycloneDX SBOM, and both container images without uploading or publishing. Tag the tested public commit with the workspace version in `server/Cargo.toml` (for example `v1.0.0-rc.1` for a release candidate, or `v1.0.0` for a final release) and push the tag explicitly. Each tag builds on Debian 12 with Rust 1.100.0, tests the daemon on `x86_64` and `aarch64`, and checks that both binaries load on Ubuntu 22.04. The container uses the version without the leading `v`. Only a final release updates `latest`.
