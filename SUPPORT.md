# Support

Memoswish is maintained as one Apache-2.0 open-source product by a single maintainer (`@getio0909`) with best-effort support for the latest `1.x` release (until `1.0.0` is final, the latest pre-release). Support moves forward with the latest `1.x` minor release, with no backport commitment, no guaranteed response time or support period, and no staffed backup.

## Where to get help

- **Documentation and guides:** Read the [Memoswish website](https://getio0909.github.io/memoswish-website/) for installation, self-hosting, Android build, MCP, and upgrade instructions.
- **Product bugs, feature requests, and discussions:** Open an issue at [GitHub Issues](https://github.com/getio0909/memoswish/issues) or start a topic in [GitHub Discussions](https://github.com/getio0909/memoswish/discussions) on the canonical public repository.
  - Until the single public-upstream cutover (OPEN7), all code changes land through the single writable upstream and are synced out; direct pull requests are not accepted on the public code repositories before cutover (website-only pull requests are welcome on [`getio0909/memoswish-website`](https://github.com/getio0909/memoswish-website)).
  - `getio0909/memoswish-server` and `getio0909/memoswish-app` are read-only component mirrors. Do not open issues or pull requests on the mirrors. The current public server download is `v1.0.0-rc.1` on `memoswish-server`, and `memoswish-app` has no public releases yet; final `1.0.0` Linux server tarballs (`x86_64` Tier 1, qualification pending; `aarch64` and GHCR Tier 2, best effort) and the signed Android APK (`com.memoswish.app`, Tier 1, qualification pending; no app-store distribution) will be published in their GitHub Releases after qualification and promotion.
- **Website and documentation site issues:** Report broken links, missing translations, or site bugs at <https://github.com/getio0909/memoswish-website/issues> (website-only pull requests are welcome there).
- **Security vulnerabilities.** Use the private reporting options in [SECURITY.md](SECURITY.md).
- **Code of Conduct concerns:** Report privately as described in [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Helpful information to include

When opening an issue, include the Memoswish version or commit, affected component (`server`, `app`, or `docs`), deployment profile (SQLite or PostgreSQL), platform, steps to reproduce, and redacted logs. Always remove credentials, tokens, personal data, and private hostnames or IP addresses before posting.
