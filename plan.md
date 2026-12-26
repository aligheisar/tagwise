## 3. Vision

### 3.1 AI producer

An OpenAI-compatible endpoint, so it works with Ollama, LM Studio, vLLM and hosted APIs.

**Setup and instructions**
- [ ] Config: base URL, model, API key (env var or config file), timeout.
- [ ] A producer with free-text instructions, for example "remove any watermark like 'sound-snap' from tags".
- [ ] Instruction templates (clean watermarks, fix casing, normalize featuring) plus saved instructions for reuse.

**How it works**
- [ ] The AI never touches files. It works on the in-memory tags after the earlier producers have run, so producer order is respected (an AI step after an artist-changing step sees the new artist).
- [ ] Use tool calling instead of parsing free text. The model returns structured changes, for example `set_tags(id, { field: value })`, and only for songs it actually changes.
- [ ] Send tags in a compact text format (TSV or one line per song with a stable id).
- [ ] Batch by token budget, so large libraries are paginated automatically.
- [ ] Diff the output against the original to produce the change set, and validate it (unknown ids, unknown fields and empty values are rejected).
- [ ] Some tasks need the whole library (for example, normalizing artist name variants). Consider a first pass that sends only the distinct values of a field.

**Dry run**
- [ ] From the song detail modal, run the AI producer on that single song and show the proposed diff before committing to a full run.
- [ ] Cache results by (instructions, input tags, model) so repeat runs are free.

### 3.2 Lyrics producer (lrclib.org)

- [ ] Fetch lyrics by title, artist, album and duration.
- [ ] Prefer synced lyrics, with a plain-text fallback.
- [ ] Decide where to store the result: the lyrics tag or a `.lrc` sidecar file.
- [ ] Rate limiting and caching of both hits and misses.

### 3.3 Folder tools

- [ ] Two-pane TUI to compare folders: missing files, duplicates and tag differences.
- [ ] Rename and move files from a tag-based pattern (`{artist}/{album}/{track} {title}`).

### 3.4 Before and after fields

- [ ] A field view (artist, album) that lists each distinct original value next to the new one.
- [ ] Merge variants into one canonical value (for example "Beyonce" and "Beyoncé"), applied to every affected song.