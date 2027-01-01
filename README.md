# Tagwise

Tagwise scans music folders, reviews proposed tag and filename changes, and
applies the changes you approve.

## Install and run

For Linux x86_64, download the binary archive from
[GitHub Releases](https://github.com/aligheisar/tagwise/releases), extract it,
and run `./tagwise` from the extracted directory.

On Arch Linux, the AUR recipes are `tagwise` for a source build and
`tagwise-bin` for the prebuilt binary. See [Tagwise releases](docs/releasing.md)
for how the packages are built and published.

To build from source, use stable Rust with Cargo and a C compiler for bundled
SQLite. From the checkout, run:

```bash
cargo run --locked -p tagwise-tui --bin tagwise
```

Append `-- ~/Music` to register, select, and scan that folder on startup.
To install the binary with Cargo, run
`cargo install --locked --path crates/tagwise-tui`, then launch `tagwise`.

## Built-in producers

Tagwise includes Split Artist Tags, Combine Artist Tags, Set Album Artist,
Remix Tag, Remove Remix Tag, and Renamer. Split Artist Tags turns delimited
artist and album artist values into separate values. Combine Artist Tags
joins multiple values into a comma-separated value. Splitting a combined
tag can also split values that originally contained a comma.

Add **Look Up Tags Online** from the producer picker to prepare catalog-based
edits for the current library. Run the step with `X` and inspect the proposed
changes in Review. It fills missing tags by default. Enable
`replace_existing` to also propose corrections to existing values.

The default source order is MusicBrainz, iTunes, then Deezer. To change it,
open the step configuration and edit `sources`. Use Space to include or
exclude a catalog, uppercase `K` to move it earlier or `J` to move it later,
and Enter to confirm. Enabled catalogs appear in lookup order, with disabled
catalogs at the bottom.

MusicBrainz searches by ISRC when available, or by title and artist. iTunes
and Deezer search by title and artist. Fallbacks require a unique exact
title and artist match and check the album when it is present. An ISRC can
identify a recording in MusicBrainz even when its title or artist is missing
or incorrect. Tagwise checks eligible catalogs concurrently at startup and
skips those that fail the startup check. Each catalog can have up to three
requests in flight. MusicBrainz and Deezer start at most one request per
second. iTunes spaces request starts by a random three to four seconds and
keeps a rolling budget of 20 searches per minute. If iTunes throttles a
request, Tagwise pauses its iTunes queue and retries once. Tagwise shows the
wait and resumes automatically when the next search slot opens. Individual timeouts
let the affected track try the next source and the catalog continue its queue. An HTTP 404 counts as a lookup miss
and does not stop the catalog. Review reports separate counts for tracks
with insufficient identifying tags, tracks with no clear match, and tracks
with no usable catalog response.

When at least three tracks share an album and album artist, iTunes can use one
track search to identify the edition and fetch its track list for the group.
Tracks without a confident album match still get individual searches.
Successful catalog responses are cached locally for up to seven days so later
runs can reuse them without spending another request. Enable
`force_refresh` to bypass saved results for a run and refresh the cache.
The `replace_existing` setting still controls which tags may change.

## Library picker

Tagwise remembers the selected library across launches. Number keys
`1`–`6` open Libraries, Overview, Tag Summary, Producers, Review, and History.

| Key | Action |
| --- | --- |
| Tab or a | Enter a library folder path |
| ↑ / ↓ or k / j | Move through registered libraries |
| Tab while typing | Complete the folder path |
| Enter | Open an up-to-date library, or scan it and press Enter again to open it. Typed folders are scanned first. |
| Delete | Remove the highlighted library from the picker |
| ? | Show keyboard shortcuts when outside a text input. |
| p | Open producer selection |
| Esc | Cancel folder entry, return from producer selection, or exit from the welcome screen |
| q | Exit when no text field is active |

The library overview displays indexed files in a folder tree and flags missing
entries. Move with `↑`/`↓` or `j`/`k`. Use `h`/`l` or `←`/`→` to collapse
and expand folders. Select a file to see its
metadata in the inspector. Press `Esc` or `b` to return to the picker.

Highlight an indexed track and press `e` to edit its tags. Press `Enter` to edit a
value, `n` to add a field, or `Delete` to remove a row. Use `u` and `R` to undo
and redo draft edits. Press `s` to save or
`Esc` to discard the draft. Each save that changes tags is recorded as an
**Edit tags** batch in History and can be undone there.

Open a History batch with `Enter` to see folders and tracks, with each producer’s
operations beneath its track. Use `←`/`→` to collapse or expand a branch.
Press `Space` to mark tracks or individual producer operations,
then `u` to undo the selection. With no marks, `u` undoes the focused row.
`U` always undoes the whole batch. A selected operation may conflict if a later
change has moved or modified its target.

Press `s` in the overview to scan the active library. The Scan panel shows
indexing activity and the result below the overview. Press `Esc` during
a scan to cancel it. The overview refreshes automatically when the scan completes.

Press `p` in the overview to open producer selection. The step list starts
empty. Press `a` to open the producer picker and `Enter` to add the highlighted
producer. Producers with arguments open their configuration page. You can add the same producer several
times and give each step its own arguments.

Use `↑`/`↓` or `j`/`k` to browse steps, uppercase `J`/`K` to reorder them,
`Enter` to reopen configuration, `cc` to replace the selected step, and
`dd` or `Delete` to remove a step. Use `r` to
refresh discovery. In the picker, press `Delete` on a custom producer, then
`Enter` to confirm removal or `Esc` to cancel.
Press `Esc` or `b` to go back. Tagwise keeps the step list for the current session.

Press `t` in the step list to browse built-in and custom templates. Built-in
templates cover artist tag normalization and removing remix suffixes before
renaming files from their titles. Press `Enter` to replace the current steps with the highlighted template,
or `u` afterward to undo the replacement. Use `s` in the step list, enter a
name, and press `Enter` to save the current steps and their arguments. Custom
templates are available across libraries and app launches. In the template
picker, highlight a custom template and press `r` to rename it or `Delete`
to open the deletion confirmation.

Press `n` from the step list or picker to create a custom producer. Edit the
metadata fields and press `s`. With Rust and Cargo installed, Cargo fetches the
matching `tagwise-sdk` release from crates.io into its local cache. The optional
**Local SDK override** can point to `crates/tagwise-sdk` in a checkout when
developing against unreleased code. TagWise saves the project in the user
plugin directory and discovers it automatically. Edit the generated
`src/main.rs` to define arguments and produce proposals.

In producer configuration, use `Enter` or `Space` to edit a field and
`←`/`→` to cycle a toggle or choice. Press `d` to restore a field's default
or unset it if it has no default. Press `Esc` to cancel the current text or choice
edit, or close configuration and keep the confirmed values.

In Producers, press `x` to run the steps in order. The progress bar at the
bottom of Operation review tracks the run. Press `F9`
to stop and save the proposals gathered so far for review, or `F4` in Review
to cancel the run. Each step sees the tags
and paths projected by the preceding steps. Use `X` to run the highlighted
step, including producers that propose
directory changes. **Set Album Artist** takes the first artist using its
selected separator characters, which default to comma and semicolon. Press `v` in the library overview to reopen
prepared batches, and use `[` and `]` to switch between saved proposal batches for that library.
Use `g`/`G` to jump to the first or last item in a list.

Review displays folders, files, and proposals that contribute to an effect.
Press `v` in Review to show all saved proposals, including rejected and
overwritten changes. Select a file to see its accepted effects and the
proposed producer sequence. Select a proposal to inspect its changes and
any recorded or inferred inputs. The built-in Renamer shows the preceding
title proposal when one exists.
Use `h`/`l` to collapse and expand branches. Use `Space` to accept or reset
the selected branch or proposal, `r` to reject it, and `A`/`R` to accept or
reject the selected folder or the focused item’s containing folder. Use `J`/`K` on a file to
reorder it among its siblings. Use `e` on a proposal to edit its destination
or edit tag fields and values individually. When adding a field with `n` or
renaming one with `f`, type to filter suggestions and highlight the best match.
Press `Enter` to confirm it, or use `↑`/`↓` to select a different field. Use
`Tab` to fill in the name before confirming. A successful edit
returns the proposal to pending for another review. The inspector shows the
proposed changes, with `PgUp`/`PgDn` to scroll. Decisions and edits are saved
as you make them. Audio files are only changed by the apply workflow.

Press `Enter` in review to open the apply confirmation, then press `Enter` again to apply the accepted operations.
In Overview and Review, `-` collapses the deepest open level across the tree and `+` opens the shallowest collapsed level.
The Apply panel shows recorded progress, conflicts, and failures. Conflicting
files are skipped. When the run finishes, press `Enter` or `Esc` to return to
the refreshed library overview.

Press `H` in the library overview to browse recorded batches for that library.
Press `Enter` to see a batch's operations and their recorded outcomes. In batch
details, press `u` to undo the highlighted operation or `U` to undo the batch's
remaining applied operations. Both actions require confirmation and record a new
batch. Rollback checks for conflicts before changing files.

Press `,` while browsing Libraries, Overview, Review, History, or Producers to
open Settings. Select **Theme** and use the left or right arrow to switch
between Classic, Midnight, Forest, Paper, and Retro Vinyl. The theme updates
immediately and is saved for your next session. Press `d` to restore defaults
or `Esc` to go back.

The Rust TUI writes its log to
`${XDG_CACHE_HOME:-~/.cache}/tagwise/logs/tagwise.log`.

## AI and review revisions

Review saves an immutable starting revision and records subsequent edits and
decisions. Press `F2` in Review to browse revisions. Use `Enter` to inspect one,
`c` to continue from it, or `s` to resume it with its saved conversation.
Continuing from an earlier revision preserves later revisions. Use `u` and
`R` to move to the parent or redo a change. The revision picker opens when
there is more than one redo choice. In History, `F2` opens saved review
revisions for an applied batch in read-only mode.

AI is off by default. Open Settings with `,`, select **AI**, and turn on
**Enable AI**. Choose a **Provider**:

- **Ollama** connects to an Ollama server on the same machine. Start Ollama
  with a chat model installed. The default **Ollama address** is
  `http://127.0.0.1:11434`.
- **OpenAI-compatible** connects to a hosted or self-hosted service that
  supports Chat Completions with JSON mode. Enter the **API base URL** (for
  example `https://api.openai.com/v1`), then the **API key** if the service
  requires one. Changing the URL clears the saved key. Remote endpoints use
  HTTPS, and loopback endpoints can use HTTP.

Use **Test connection** or press `t` to check the server. Select a model in
the **Model** row, use `/` to search the list, or press `m` to enter a model
ID directly. Context tokens, generation tokens, timeout, and the maximum
number of model calls are configurable in the same section.

The configured provider receives prompts and the review or library context
needed for each request. When you select a hosted endpoint, that data is sent
to the service. The API key is masked in Settings and saved in the local
SQLite database.

From Library Overview or the track list in Tag Summary, press `Space` to
mark tracks or folders. Selecting advances to the next row, and a folder
selects all its tracks in the current view, including collapsed subfolders.
Press `F3` to transfer the selection to workspace chat and clear the row
highlights. The Tag
Summary group list can attach all tracks in marked groups. In History,
`Space` marks batches. Press `F8` to open or close workspace chat from any
screen, including dialogs. `Tab` returns focus to the application and
Attachments apply to the next message you send. Use `/detach` to remove them
before sending.

Workspace chat can inspect indexed tags, summarize History, look up public
recording metadata when requested, and queue tag edits or producer steps.
Catalog searches try MusicBrainz, iTunes, and Deezer in that order until a
source returns matches. Ask for a specific catalog to search it directly.
You can also ask the assistant to correct titles from filenames or separate
semicolon-delimited artists in a named library. Press `F7` after the turn to
open the pending proposals for review. Workspace conversation history lasts for the current session.

Use `/permission` to open the access picker. The current level is highlighted.
Press Enter to save your choice or Esc to cancel. The selection
applies to both chats and is saved in the local TagWise database.

- **Read** allows library, history, review, and catalog inspection.
- **Review** also allows preparing proposals and changing review
  decisions. This is the default.
- **Full** also allows applying accepted proposals, rolling back
  changes, managing registered libraries and producers, scanning, and
  supported track repairs. Ask explicitly for file changes or maintenance.

In Review, press `F3` to open the assistant, `Enter` to send an
instruction, `Tab` to return focus to Review, and `F4` to cancel an active
turn while the assistant has focus. Each successful turn commits its review
changes together. If the review changes during the turn, reopen or resubmit
against the current state. Applying the batch still uses the normal review
confirmation. Conversation text is stored in the local TagWise database.

When the assistant needs clarification, the open chat displays a question
dialog. Choose an option or type an answer. Yes/no questions accept `y` or
`n`. Press `Esc` to dismiss a question and use `/question` to reopen it.

You can ask the assistant to group artist or album edits, compare related
tracks, preview a bulk decision, inspect a folder split, or explain a saved
revision. Ask it to flag proposals that need a decision. It focuses the first
flagged proposal in Review, and `/next` cycles through the current queue.

The **AI Instructions** producer appears in Producers when AI is enabled.
Add the step and enter an instruction or choose a preset to fill in editable
starting text. Press `x` to run the pipeline or `X` to run the selected step.
The AI run preview shows indexed scope, provider, possible evidence, and a
track-page request estimate before model requests begin. The planner can
choose grouped exact-value mappings, related-track pages, or, when allowed,
directory summaries. Enable `whole_directories` and run the step individually
with `X` for whole-directory proposals.

The proposal inspector shows producer evidence when available. Producer
notices summarize explicitly skipped ambiguous items and pages outside the
request budget. Proposals start in the configured **Default batch item state**.


The [AI integration design](docs/ai-integration-design.md) describes the architecture.

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `TAGWISE_DATA_DIR` | `${XDG_DATA_HOME:-~/.local/share}/tagwise` | Directory containing `tagwise.sqlite3` and the plugin build cache. |
| `TAGWISE_CONFIG_DIR` | `${XDG_CONFIG_HOME:-~/.config}/tagwise` | Base configuration directory. |
| `TAGWISE_PLUGIN_DIR` | `plugins` under the configuration directory | Custom Cargo producer projects. |
| `TAGWISE_FILESYSTEM_CONCURRENCY` | `64` | Maximum concurrent metadata reads during scans (1–256). |
| `TAGWISE_TAG_WRITE_CONCURRENCY` | `8` | Maximum parallel tag writes within a batch (1–256). |
| `TAGWISE_TAG_WRITE_BATCH_SIZE` | `128` | Maximum number of tag writes per batch (1–4096). |

If you previously used the Bun app, register and rescan your music folders
to build the Rust index.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

With Ollama running, you can also run the terminal end-to-end test against an
installed chat model. It generates proposals, reviews them, branches from
the baseline, and applies an approved change to a temporary audio fixture.

```bash
TAGWISE_OLLAMA_MODEL=ornith:9b cargo test --locked -p tagwise-tui \
  --test terminal_e2e local_ai_produces_reviews_branches_and_applies -- --ignored
```

See the [metadata documentation](docs/metadata.md) for supported formats
and edit semantics, and the [producer SDK guide](docs/producer-sdk.md) for
the process protocol and runnable examples.

## Performance timings

The Rust TUI writes timings to `$XDG_CACHE_HOME/tagwise/logs/tagwise.log`
(default `~/.cache/tagwise/logs/tagwise.log`). CLI commands log to stderr.
Timing records use `duration_ms` and cover library scans, directory discovery,
indexing, producer discovery and execution, proposal validation, batch
persistence, review loading, and applying changes.

Interactive proposal generation captures SHA-256 for proposed files whose
index deferred hashing. The proposal uses the file identity recorded at scan
time. Accepting a proposal verifies the file contents, and applying changes
verifies them again. Directory proposals still capture a
complete tree baseline during generation.

To time a fresh Rust index and an unchanged rescan against a real library,
run the existing integration test with a temporary database:

```bash
TAGWISE_E2E_LIBRARY=/path/to/music cargo test --release -p tagwise-database \
  --test synchronization_e2e real_library_synchronization -- --ignored --nocapture
```
