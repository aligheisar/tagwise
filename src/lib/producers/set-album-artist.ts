import type { Library } from "#/types/library";
import type { Operation } from "#/types/operation";
import type { Producer } from "#/types/producer";

/** Extracts the first artist from combined artist strings and sets it as albumArtist. */
export class SetAlbumArtistProducer implements Producer {
  readonly description =
    "Take the first artist from the artist tag and set it as albumArtist.";
  readonly name = "set-album-artist";
  readonly title = "Set Album Artist";
  readonly version = "1.0.0";
  readonly args = [
    {
      default: [",", ";"],
      description: "Characters used to split combined artist names.",
      key: "separators",
      options: [
        { label: "Comma", value: "," },
        { label: "Semicolon", value: ";" },
        { label: "Ampersand", value: "&" },
        { label: "Slash", value: "/" },
      ],
      title: "Separator characters",
      type: "multi-select" as const,
    },
  ];

  produce(
    library: Library,
    args?: { separators?: string[] },
  ): Promise<Operation[]> {
    const operations: Operation[] = [];
    const separators = args?.separators ?? [",", ";"];

    for (const item of library.items) {
      if (item.status === "error") continue;

      const artists = item.tags.artist ?? [];
      if (artists.length === 0) continue;

      // Get the first artist value
      let firstArtist = artists[0]?.trim() ?? "";
      if (!firstArtist) continue;

      // If there's only one artist and it doesn't contain any separator, use as-is
      if (
        artists.length === 1 &&
        !separators.some((sep) => firstArtist.includes(sep))
      ) {
        // Already a single artist, check if we need to update albumArtist
        const currentAlbumArtist = item.tags.albumArtist?.[0]?.trim();
        if (currentAlbumArtist === firstArtist) continue;
        operations.push({
          id: `${this.name}-${item.path}`,
          path: item.path,
          producedBy: this.name,
          tags: { albumArtist: [firstArtist] },
          type: "tag-update",
        });
        continue;
      }

      // Split by all configured separators and take the first segment
      const segments = separators.reduce<string[]>(
        (acc, sep) => acc.flatMap((s) => s.split(sep)),
        [firstArtist],
      );
      firstArtist = segments[0]?.trim() ?? firstArtist;

      if (!firstArtist) continue;

      const currentAlbumArtist = item.tags.albumArtist?.[0]?.trim();
      if (currentAlbumArtist === firstArtist) continue;

      operations.push({
        id: `${this.name}-${item.path}`,
        path: item.path,
        producedBy: this.name,
        tags: { albumArtist: [firstArtist] },
        type: "tag-update",
      });
    }

    return Promise.resolve(operations);
  }
}
