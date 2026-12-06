# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| Latest `1.x` release (until `1.0.0` is final, the latest pre-release) | Yes |
| Older releases (no backport commitment to older minors) | No |

Memoswish is maintained as one Apache-2.0 open-source product (with no separate commercial security tier) by a single maintainer (`@getio0909`), who handles security and serious data integrity issues on a best-effort basis. Support moves forward with the latest `1.x` minor release, with no guaranteed response time or support period and no staffed backup.

## Reporting a vulnerability

Use [private vulnerability reporting in the canonical repository](https://github.com/getio0909/memoswish/security/advisories/new) for product vulnerabilities. You can also report privately in the affected server or app mirror under **Security → Report a vulnerability**.

Use the [website repository's private advisory form](https://github.com/getio0909/memoswish-website/security/advisories/new) for website-only vulnerabilities.

**Do not** post vulnerability details, exploit payloads, or unpatched security issues in public issues, pull requests, or discussions.

When submitting a report, include:

- Whether the issue affects the server, the app, or both
- The affected version or commit
- Platform, deployment profile (SQLite or PostgreSQL), or relevant feature flags
- Impact and a minimal reproduction

Remove real credentials, tokens, user data, and private deployment addresses before submitting. If GitHub private vulnerability reporting is unavailable, open a brief issue on <https://github.com/getio0909/memoswish/issues> noting only that the private reporting form is unavailable, and keep all vulnerability details out of the public issue.

The maintainer coordinates disclosure after assessing impact and verifying the fix. Release notes describe affected versions and any upgrade and recovery steps.
