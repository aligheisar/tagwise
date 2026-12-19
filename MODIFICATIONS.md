# fixes:

- after applying operations ability to go back on welcome page
- removing a folder not cause the cache list to purge
- args default values should be passed by engine not produce fn
- multi-select view is not working correctly
- make a reusable multi-select component
- producers should be off by default
- last producer selection should be saved so next time open with same selection (not args just selection)
- persistent producer select after tab switch
- `split-artist-tags` sort the artist and the diff from original get messed up even if artist are separated
- adding toggle for `set-album-artist` to only include empty album artist field.

# changes:

- handling logics on backend not tui workflow.
  - presentation layer should only show not decide.