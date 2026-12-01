# Maintainers

## Maintainer

- [`@getio0909`](https://github.com/getio0909) — solo maintainer

The maintainer provides best-effort support for the latest `1.0.x` release (until `1.0.0` is final, the latest pre-release). There is no guaranteed response time or support period and no staffed backup. See [SECURITY.md](SECURITY.md) for private vulnerability reporting.

## Repository responsibilities

- **[getio0909/memoswish](https://github.com/getio0909/memoswish):** Canonical repository for source code, issues, discussions of changes, pull requests, and product security advisories.
- **[getio0909/memoswish-server](https://github.com/getio0909/memoswish-server):** Read-only mirror synced from `getio0909/memoswish`. Hosts Linux server release tarballs and container image release documentation.
- **[getio0909/memoswish-app](https://github.com/getio0909/memoswish-app):** Read-only mirror synced from `getio0909/memoswish`. Hosts Android release packages.
- **[getio0909/memoswish-website](https://github.com/getio0909/memoswish-website):** Independent repository for the English and Simplified Chinese documentation website. Website issues, pull requests, and website-only security reports stay there.

## Release-note labels

GitHub auto-generated release notes (`.github/release.yml`) group pull requests by the following labels:

| Category | Labels |
| --- | --- |
| Breaking changes | `breaking` |
| Security | `security` |
| Features | `enhancement`, `feature` |
| Fixes | `bug`, `fix` |
| Documentation | `documentation`, `docs` |
| Dependencies | `dependencies` |
| Other | All other merged pull requests |
| Excluded | `ignore-for-release` |
