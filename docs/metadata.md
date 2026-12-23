# Metadata adapter

`tagwise-metadata` provides the `MetadataStore` interface and `LoftyMetadata` implementation. It exposes TagWise-owned snapshots and errors; Lofty types do not appear in the interface or core domain. `read` reads the primary tag, falling back to the first tag when a primary tag is absent. It does not merge multiple tag formats. `read_artwork_details` additionally reports the ID3 picture type code, image dimensions when recognizable, MIME type, description and bytes. A container with no picture type reports 0 (other). The MIME type is `application/octet-stream` if absent.

The supported text field names are `title`, `artist`, `album`, `album_artist`, `genre`, `date`, `track`, `track_total`, `disc`, `disc_total`, `composer`, `comment`, `lyrics`, and `copyright`. Values are ordered lists; setting a field replaces all its values and removing a field removes all of them. Empty lists, empty strings, embedded NULs, duplicate field edits and unknown names are rejected. Field names accept case and separator variants such as `albumArtist`, `albumartist`, and `ALBUM ARTIST`. The aliases `year`, `trackNumber`, `discNumber`, `totalTracks`, and `totalDiscs` resolve to their canonical fields. ID3 lyrics map to unsynchronized lyrics. These are the fields exposed by the snapshot, not an exhaustive listing of all metadata stored in a file. Other fields and format-specific data remain in the file and are checked for preservation when writing. ID3 URL locator items are normalized only for Lofty’s write representation and checked again after reading the staged file.

## Formats verified with real files

| Container | Primary tag | Text and multi-value artists | Artwork |
| --- | --- | --- | --- |
| MP3 | ID3v2 | Read/write; artist and album artist lists round-trip | PNG and JPEG; new picture is front cover |
| FLAC | Vorbis comments | Read/write; artist and album artist lists round-trip | PNG and JPEG; new picture is front cover |
| M4A, MP4 (audio) | MP4 ilst | Read/write; artist and album artist lists round-trip | PNG and JPEG; MP4 has no picture type or description |

Tests exercise each listed text field individually and track/disc numbers together with their totals. A total without its associated number is not representable in some formats; an edit that fails to round-trip returns an error. Field and value combinations that Lofty cannot represent are rejected after verification rather than silently truncated. MPEG audio, FLAC and MP4 audio are recognized by content; other formats, including Ogg Vorbis, are explicitly unsupported by this adapter even if Lofty itself supports them. MP4 video and other codecs or file variants are not covered by the fixture tests and are not claimed as supported.

## Editing and safety

`write_copy(source, destination, edit)` creates a separate file and never replaces an existing destination, including the source itself. It copies into a temporary file in the destination directory, edits only the primary tag, reads the result again, compares requested common fields, all exposed tag items and pictures, and format-specific remainders, then installs the output without clobbering. It preserves the source's permission bits. A failure removes the temporary file and leaves the source and any existing destination unchanged. It does not install an edit back over the source, make backups, validate library containment or protect against an external source change during copying: those responsibilities belong to the operation engine. The application must route modifications through that engine.

When an edited MP3 field also exists in ID3v1, Tagwise synchronizes title, artist, album, comment, track, genre, or year if the new value can be stored losslessly. ID3v1 text fields accept one Latin-1 value within their fixed widths. Removing an ID3v1 year is rejected because the strict parser requires four digits. Overlapping edits in other secondary tag formats are rejected to avoid leaving a conflicting stale value. Secondary tags are otherwise retained and checked. Parsing uses Lofty's strict mode. An explicit four-digit date edit can repair a blank ID3v1 year on the staged copy before strict parsing resumes. Errors indicate parse, unsupported field/format, invalid request, write, or failed round-trip. Format-specific remainders are checked using Lofty's representation; data that Lofty itself cannot parse may be rejected before editing.

Artwork `Keep` leaves every picture intact. `Replace` replaces all pictures in the primary tag with one supplied picture; `Remove` removes all pictures from it. Replacement accepts JPEG or PNG and checks the image signature against the supplied MIME type, but is not a full image decoder. MP4 cannot represent a description; an attempted replacement with one fails verification. Artwork edits are potentially destructive and require the operation engine's backup and history policy before application to a user's library.

## Test fixtures

`crates/tagwise-metadata/tests/roundtrip.rs` runs file-to-file workflows and reopens the resulting audio files, without an external process or network. Its silent audio fixtures were generated specifically for this project from FFmpeg's `anullsrc` (44.1 kHz mono, 0.15 s), using `libmp3lame`, `flac`, `aac`, and `libvorbis`; the MP4 fixture is a copy of the M4A container with an MP4 extension. The Ogg file tests unsupported-format behavior. The 1×1 PNG and 2×2 JPEG were generated for the tests as solid-color images. These synthetic fixtures contain no third-party music or artwork. The suite also creates files with private Vorbis, ID3 and MP4 metadata to test preservation, checks artwork replacement, and exercises failed writes and destination collisions. Run it with `cargo test -p tagwise-metadata --test roundtrip`.

For reading, an MP3 with a malformed ID3v1 year is retried using Lofty's
best-attempt parser, which omits the invalid year. That retry also uses Lofty's
best-effort behavior for any other malformed data in the same file. Other
strict parsing errors are reported normally. Metadata writes continue to use
strict parsing and reject such files, protecting secondary tags from silent
changes. Reading and indexing do not modify the source file.

## Deferred compatibility work

Some MP3s store a blank four-byte year in ID3v1. When an edit supplies a four-digit year, Tagwise updates those four bytes in the staged copy and then parses and verifies the file in strict mode. Edits without a replacement year and files with nonblank malformed years still return a parse error.

During Phase 13 real-library compatibility work, investigate supporting edits to these files while preserving the original ID3v1 bytes and other metadata. Use synthetic fixtures and temporary copies, and retain the current safe rejection unless preservation can be verified. Do not repair or remove a tag silently.
