[简体中文](README.zh-CN.md)

# Memoswish Server

[![CI](https://github.com/getio0909/memoswish-server/actions/workflows/server.yml/badge.svg)](https://github.com/getio0909/memoswish-server/actions/workflows/server.yml) [![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

> **Read-only mirror:** This repository is a read-only mirror of `server/`. For the full public source, see [**getio0909/memoswish**](https://github.com/getio0909/memoswish). Use the Issues and Discussions links below for feedback and [SECURITY.md](SECURITY.md) for private vulnerability reports. Until the single public-upstream cutover (OPEN7), code changes land through the single writable upstream rather than direct pull requests on the public repositories. [GitHub Releases](https://github.com/getio0909/memoswish-server/releases) in this repository currently publish `v1.0.0-rc.1`; final `1.0.0` Linux server tarballs and GHCR container image release documentation will be published here after qualification and promotion.

Website and docs: <https://getio0909.github.io/memoswish-website/>

The Rust server for Memoswish (忆刷), a single Apache-2.0 open-source swipe-based microlearning app currently in its 1.0 release candidate phase and under continuous public development. The server provides the app's HTTP API, generates review feeds with FSRS, and lets users import Anki decks and Memoswish DeckPacks. MCP clients can manage learning content over stdio or Streamable HTTP. By default, the server uses SQLite and local asset storage. Other deployments can use PostgreSQL and S3-compatible storage.

## Downloads

The current public server download is `v1.0.0-rc.1` under [GitHub Releases](https://github.com/getio0909/memoswish-server/releases). Final `1.0.0` prebuilt Linux tarballs (`x86_64` and `aarch64`), CycloneDX SBOMs, `SHA256SUMS` manifests, Sigstore bundles, and GHCR container image digests will be published only through [GitHub Releases](https://github.com/getio0909/memoswish-server/releases) and GHCR after qualification and promotion (no app stores). See the [website download guide](https://getio0909.github.io/memoswish-website/download/) for current `v1.0.0-rc.1` verification commands and inventory.

For `1.0.0`, `x86_64` is Tier 1 (qualification pending) for a single instance with SQLite or PostgreSQL and local disk. The `aarch64` tarball and both OCI architectures are Tier 2 (best effort), with CI smoke tests and best-effort support. Maintenance is best-effort by a single maintainer for the latest `1.x` release. Check each release's notes for qualification results.

After `1.0.0` promotion, set `tag` to the version you downloaded, download all seven assets into an empty directory, and run the following commands before extracting your architecture's tarball and `memoswish-deployment-helpers.tar.gz` (for `v1.0.0-rc.1`, follow the [website download guide](https://getio0909.github.io/memoswish-website/download/)):

```sh
tag=v1.0.0
gh attestation verify SHA256SUMS --bundle provenance.sigstore.json --repo getio0909/memoswish-server \
  --cert-identity "https://github.com/getio0909/memoswish-server/.github/workflows/release.yml@refs/tags/$tag" --source-ref "refs/tags/$tag"
sha256sum --strict -c SHA256SUMS
```

## Requirements

You need stable Rust with Cargo, rustfmt, and Clippy. The verified toolchain is Rust 1.100.0. The build also needs a C/C++ toolchain and CMake. The commands below use GNU Make and curl.

## Quick start

Run this from the repository root.

```sh
make run-server
```

The server listens on `127.0.0.1:8787` and seeds demo cards on first startup. From another terminal, check that it is running.

```sh
curl --fail http://127.0.0.1:8787/v1/server-info
```

Connect with the [Memoswish app](https://github.com/getio0909/memoswish-app) (or build from the [full repository](https://github.com/getio0909/memoswish)). To launch the server from a local MCP client, use `make mcp-stdio`.

## Configuration

Start with [the embedded configuration example](server/config/memoswishd.example.toml) and pass it to `memoswishd` with the global `--config` flag. Where an override is available, CLI flags take precedence over environment variables, which take precedence over the TOML file and built-in defaults. Single-user mode grants access without login, so keep the default bind address for local development. Speech synthesis is unconfigured by default.

[The horizontal configuration example](server/config/memoswishd.horizontal.example.toml) requires external PostgreSQL, Redis, and S3-compatible object storage. Optional authentication, speech, and mail providers need their own configuration.

## Build and test

Run these from the repository root.

```sh
cargo build --locked --manifest-path server/Cargo.toml -p memoswishd
make server-check
```

The default workspace tests use SQLite. Ignored integration tests have separate prerequisites, such as PostgreSQL, Redis, espeak-ng, or backup utilities.

## Layout

- `server/` contains the Cargo workspace, configuration examples, and container files.
- `protocol/` contains the JSON schemas and wire fixtures. `compatibility/` contains the historical protocol and migration fixtures.
- `brand/` provides shared build metadata. `scripts/` provides test and backup utilities.
- `deploy/` contains single-instance service, reverse-proxy, and monitoring examples.

## Contributing, support, and security

Open [Issues](https://github.com/getio0909/memoswish/issues) or [Discussions](https://github.com/getio0909/memoswish/discussions) in the canonical public repository [getio0909/memoswish](https://github.com/getio0909/memoswish); until the single public-upstream cutover (OPEN7), code changes land through the single writable upstream rather than direct pull requests on the public repositories. Read [CONTRIBUTING.md](CONTRIBUTING.md), [SUPPORT.md](SUPPORT.md), [MAINTAINERS.md](MAINTAINERS.md), and the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

[Apache-2.0](LICENSE). See [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) for dependency notices. Brand artwork in this repository is under the same license. The license does not grant permission to use the Memoswish name or logo as a trademark (section 6).
