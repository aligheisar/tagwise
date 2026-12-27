# Tagwise releases

## GitHub and crates.io

The [release workflow](../.github/workflows/release.yml) starts when a
`vMAJOR.MINOR.PATCH` tag is pushed. It checks that the tag matches the
workspace version, runs CI, and builds Linux x86_64 binary and source archives.
It publishes any missing versions of `tagwise-core`, `tagwise-plugin-protocol`,
and `tagwise-sdk` to crates.io in dependency order, then publishes the archives
and `SHA256SUMS` to GitHub.

## Arch User Repository

The [AUR recipes](../packaging/aur) provide two ways to install Tagwise.
`tagwise` builds from the released source archive. `tagwise-bin` installs the
prebuilt Linux x86_64 executable.

AUR publishing is disabled by default. When enabled, the
[AUR workflow](../.github/workflows/aur.yml) runs after the GitHub release. It
verifies both archives against `SHA256SUMS`, updates the package recipes and
metadata, and builds and lints the packages on Arch Linux before publishing.
It skips packages that already have the same or a newer version. The workflow
also supports building and linting an existing release without publishing it.
