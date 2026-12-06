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

Download all seven assets from the same release. Verify the checksum signature and all five payloads using the workflow identity and tag in the [download instructions](README.md#downloads). Each tarball has its own CycloneDX SBOM.

For the OCI index, set `tag` to the release tag and `digest` to the full `sha256:…` index digest in its release notes.

```sh
repo=getio0909/memoswish-server
gh attestation verify "oci://ghcr.io/$repo@$digest" --bundle-from-oci --repo "$repo" \
  --cert-identity "https://github.com/getio0909/memoswish-server/.github/workflows/release.yml@refs/tags/$tag" --source-ref "refs/tags/$tag"
```

### Maintainer release workflow

Dispatch **Server release** from the default branch with `dry_run=true` and the full public source commit to rehearse. Push matching version tags to the public full and server repositories, with the full tag available before the server build starts. Each server tag builds on Debian 12 with Rust 1.100.0, tests the daemon on `x86_64` and `aarch64`, and checks that both binaries load on Ubuntu 22.04. An RC tag publishes a prerelease. A final tag stages a draft. **Promote server release** publishes the approved draft and tags its verified index.
