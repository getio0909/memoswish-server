# Maintainers

## Maintainer

- [`@getio0909`](https://github.com/getio0909) — solo maintainer

The maintainer provides best-effort support for the latest `1.x` release (until `1.0.0` is final, the latest pre-release). Support moves forward with the latest `1.x` minor release with no backport commitment to older minors, no guaranteed response time or support period, and no staffed backup. See [SECURITY.md](SECURITY.md) for private vulnerability reporting.

## Repository responsibilities

- **[getio0909/memoswish](https://github.com/getio0909/memoswish):** Canonical public repository for published source code, issues, discussions of changes, and product security advisories. Until the single public-upstream cutover (OPEN7), all code changes land through the single writable upstream and are synced out; direct pull requests on `getio0909/memoswish` will open after cutover.
- **[getio0909/memoswish-server](https://github.com/getio0909/memoswish-server):** Read-only server mirror. Publishes Linux server release tarballs and GHCR container image release documentation (currently `v1.0.0-rc.1`; final `1.0.0` binaries — `x86_64` Tier 1, qualification pending; `aarch64` and GHCR Tier 2, best effort — will be published after qualification and promotion).
- **[getio0909/memoswish-app](https://github.com/getio0909/memoswish-app):** Read-only app mirror. No public release is published yet; the final `1.0.0` signed Android APK (`com.memoswish.app`, Tier 1, qualification pending; no app-store distribution) will be published here after qualification and promotion.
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
