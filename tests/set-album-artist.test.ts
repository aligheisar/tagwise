import { describe, expect, test } from "bun:test";
import { SetAlbumArtistProducer } from "../src/lib/producers/set-album-artist";
import type { Library } from "../src/types/library";

function createLibrary(items: Library["items"]): Library {
  return { cachedAt: new Date(), items, root: "/music" };
}

describe("SetAlbumArtistProducer", () => {
  const producer = new SetAlbumArtistProducer();

  test("uses default separators when no args provided", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {
            artist: ["Artist One, Artist Two"],
          },
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.flac",
        path: "/music/track.flac",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["Artist One"] },
        type: "tag-update",
      },
    ]);
  });

  test("handles semicolon-separated artists with default separators", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.m4a",
          status: "ok",
          tags: {
            artist: ["Artist A; Artist B"],
          },
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.m4a",
        path: "/music/track.m4a",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["Artist A"] },
        type: "tag-update",
      },
    ]);
  });

  test("handles ampersand-separated artists when selected", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.mp3",
          status: "ok",
          tags: {
            artist: ["Artist X & Artist Y"],
          },
        },
      ] as Library["items"]),
      { separators: ["&"] },
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.mp3",
        path: "/music/track.mp3",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["Artist X"] },
        type: "tag-update",
      },
    ]);
  });

  test("skips item if artist tag is empty", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {},
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toHaveLength(0);
  });

  test("skips item if already has correct albumArtist", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {
            artist: ["Solo Artist"],
            albumArtist: ["Solo Artist"],
          },
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toHaveLength(0);
  });

  test("updates albumArtist even when artist is single value without separator", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {
            artist: ["New Artist"],
            albumArtist: ["Old Artist"],
          },
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.flac",
        path: "/music/track.flac",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["New Artist"] },
        type: "tag-update",
      },
    ]);
  });

  test("handles multi-value artist array by taking first element", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {
            artist: ["First Artist", "Second Artist"],
          },
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.flac",
        path: "/music/track.flac",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["First Artist"] },
        type: "tag-update",
      },
    ]);
  });

  test("splits by multiple separators in sequence", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/track.flac",
          status: "ok",
          tags: {
            artist: ["Artist One/Artist Two; Artist Three"],
          },
        },
      ] as Library["items"]),
      { separators: [",", ";", "&"] },
    );

    expect(operations).toEqual([
      {
        id: "set-album-artist-/music/track.flac",
        path: "/music/track.flac",
        producedBy: "set-album-artist",
        tags: { albumArtist: ["Artist One/Artist Two"] },
        type: "tag-update",
      },
    ]);
  });

  test("skips error items", async () => {
    const operations = await producer.produce(
      createLibrary([
        {
          path: "/music/bad.flac",
          status: "error",
        },
      ] as Library["items"]),
      {},
    );

    expect(operations).toHaveLength(0);
  });
});
