# Contributing to Memoswish Server

> **Read-only mirror:** `getio0909/memoswish-server` is a read-only component mirror. Do not open issues or pull requests in this repository—changes made directly here are overwritten on sync.

Submit all bug reports, feature requests, and discussions of changes in the canonical public repository. Until the single public-upstream cutover, all code changes land through the single writable upstream and are synced out—do not open direct pull requests on the public code repositories before cutover (website-only pull requests are welcome on [`getio0909/memoswish-website`](https://github.com/getio0909/memoswish-website)):

- Issues: <https://github.com/getio0909/memoswish/issues>
- Discussions: <https://github.com/getio0909/memoswish/discussions>
- Full contributor guide (including Apache-2.0 licensing and voluntary DCO): <https://github.com/getio0909/memoswish/blob/main/CONTRIBUTING.md>
- Private security reports: [SECURITY.md](SECURITY.md) (<https://github.com/getio0909/memoswish/security/advisories/new>)

Follow the [Code of Conduct](CODE_OF_CONDUCT.md) in all issues and discussions. See [SUPPORT.md](SUPPORT.md) and [MAINTAINERS.md](MAINTAINERS.md) for maintenance scope (single-maintainer best-effort support for the latest `1.x` release).

## Local server checks (mirror checkout)

The commands below verify the server tree locally. Until the single public-upstream cutover, propose changes through issues or discussions in [`getio0909/memoswish`](https://github.com/getio0909/memoswish); direct public pull requests open on `getio0909/memoswish` after cutover, where server, app, and wire-contract changes are reviewed together.

- Keep HTTP and MCP transports behind the shared application interfaces, and depend on the traits in `memoswish-core` for storage and external services. Add paired SQLite and PostgreSQL migrations and preserve existing migrations.
- Run `make server-check` for formatting, Clippy, and unit tests. CI runs `make server-lint` and `make server-test` separately on Rust 1.100.0.
- Run `cargo +1.88.0 check --locked --workspace --all-targets` from `server/` to verify the minimum supported Rust version.
- Run `make supply-chain-check` to validate the exception ledger and locked dependencies.
- Run `make server-integration` from a Git checkout with a commit at `HEAD`. Set `MEMOSWISH_TEST_POSTGRES_URL` to a disposable PostgreSQL database whose user can create databases and `MEMOSWISH_TEST_REDIS_URL` to a dedicated Redis instance on `127.0.0.1` on a port other than `6379`. The suite creates and removes database fixtures in that PostgreSQL instance and flushes the dedicated Redis instance's script cache. CI uses PostgreSQL 17 and Redis 7, plus `espeak-ng`, PostgreSQL client tools, `sqlite3`, Node.js 24, Git, GNU coreutils, `binutils`, and `flock`. Run one integration suite at a time against those services.

## Releases and verification (maintainer reference)

GitHub Releases on `getio0909/memoswish-server` currently publish `v1.0.0-rc.1`; final `1.0.1` Linux server tarballs (`x86_64` Tier 1, qualification pending; `aarch64` Tier 2, best effort) and GHCR container image release documentation (Tier 2, best effort) will be published here after qualification and promotion.

### Verifying a downloaded release

Download all seven assets from the same release. Verify the checksum signature and all five payloads using the workflow identity and tag in the [download instructions](README.md#downloads). Each tarball has its own CycloneDX SBOM.

For the OCI index, set `tag` to the release tag and `digest` to the full `sha256:…` index digest in its release notes.

```sh
repo=getio0909/memoswish-server
gh attestation verify "oci://ghcr.io/$repo@$digest" --bundle-from-oci --repo "$repo" \
  --cert-identity "https://github.com/getio0909/memoswish-server/.github/workflows/release.yml@refs/tags/$tag" --source-ref "refs/tags/$tag"
```

### Maintainer release workflow

Dispatch **Server release** from `release/1.0` with `dry_run=true` and the full public source commit to rehearse a 1.0 release. Create matching version tags from the protected `release/1.0` branch in both the full and server repositories. Push the full tag before the server tag so the build can resolve the exact deployment source. Each server tag builds on Debian 12 with Rust 1.100.0, tests the daemon on `x86_64` and `aarch64`, and checks that both binaries load on Ubuntu 22.04. RC and final tags stage separate verified drafts and retain their images by digest. Dispatch **Promote server release** from the default branch with the final tag, approved release ID and SHA-256 of the original snapshot to publish the draft and tag its verified index.
