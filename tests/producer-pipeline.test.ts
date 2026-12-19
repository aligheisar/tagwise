import { describe, expect, test } from "bun:test";
import { ProducerRepository } from "../src/repositories/producer.repository";
import { runProducerPipeline } from "../src/services/producer-pipeline.service";
import { ProducerService } from "../src/services/producer.service";
import type { Library } from "../src/types/library";
import type { Producer } from "../src/types/producer";

describe("runProducerPipeline", () => {
  test("projects each proposal before passing the library to the next producer", async () => {
    const library = {
      cachedAt: new Date("2026-01-01T00:00:00Z"),
      items: [
        {
          path: "/music/track.mp3",
          status: "ok",
          tags: { title: ["Original"], track: 1, year: 2020 },
        },
      ],
      root: "/music",
    } as Library;
    let secondProducerPath: string | undefined;
    let secondProducerTitle: string | undefined;

    const renameProducer: Producer = {
      name: "renamer",
      title: "Renamer",
      version: "1.0.0",
      produce: async () => [
        {
          id: "rename-track",
          newPath: "/music/renamed.mp3",
          oldPath: "/music/track.mp3",
          type: "rename",
        },
      ],
    };
    const tagProducer: Producer = {
      name: "tagger",
      title: "Tagger",
      version: "1.0.0",
      produce: async (snapshot) => {
        const item = snapshot.items[0];
        if (item?.status === "ok") {
          secondProducerPath = item.path;
          secondProducerTitle = item.tags.title?.[0];
        }
        return [
          {
            id: "tag-track",
            path: "/music/renamed.mp3",
            tags: { album: "Projected", year: 2024 },
            type: "tag-update",
          },
        ];
      },
    };

    const result = await runProducerPipeline(library, [
      renameProducer,
      tagProducer,
    ]);
    const projectedItem = result.projectedLibrary.items[0];

    expect(secondProducerPath).toBe("/music/renamed.mp3");
    expect(secondProducerTitle).toBe("Original");
    expect(projectedItem?.status).toBe("ok");
    if (projectedItem?.status === "ok") {
      expect(projectedItem.tags.album).toEqual(["Projected"]);
      expect(projectedItem.tags.year).toBe(2024);
      expect(projectedItem.tags.track).toBe(1);
    }
    expect(library.items[0]?.path).toBe("/music/track.mp3");
    expect(result.operations.map(({ type }) => type)).toEqual([
      "rename",
      "tag-update",
    ]);
    expect(result.operations.map(({ producedBy }) => producedBy)).toEqual([
      "renamer",
      "tagger",
    ]);
    expect(result.operations[1]?.metadata).toMatchObject({
      filePath: "/music/track.mp3",
      previousTags: { album: undefined, year: 2020 },
      producerName: "tagger",
    });
  });

  test("assigns producer identity in the single-producer service too", async () => {
    const repository = new ProducerRepository();
    repository.register({
      name: "direct-producer",
      title: "Direct Producer",
      version: "1.0.0",
      produce: async () => [
        {
          id: "rename-track",
          newPath: "/music/renamed.mp3",
          oldPath: "/music/track.mp3",
          type: "rename",
        },
      ],
    });
    const service = new ProducerService(repository);

    const operations = await service.run("direct-producer", {
      cachedAt: new Date(),
      items: [],
      root: "/music",
    } as Library);

    expect(operations[0]?.producedBy).toBe("direct-producer");
  });

  test("passes configured arguments to each producer and merges its defaults", async () => {
    const library = {
      cachedAt: new Date(),
      items: [],
      root: "/music",
    } as Library;
    let receivedArguments:
      | Record<string, string | number | boolean | string[]>
      | undefined;
    const producer: Producer = {
      args: [
        {
          default: ", ",
          key: "separator",
          title: "Join character",
          type: "string",
        },
        {
          default: 10,
          key: "limit",
          title: "Limit",
          type: "number",
        },
        {
          key: "requiredCount",
          required: true,
          title: "Required count",
          type: "number",
        },
        {
          key: "optionalText",
          title: "Optional text",
          type: "string",
        },
        {
          key: "optionalCount",
          title: "Optional count",
          type: "number",
        },
      ],
      name: "combine",
      title: "Combine",
      version: "1.0.0",
      produce: async (_snapshot, args) => {
        receivedArguments = args;
        return [];
      },
    };

    await runProducerPipeline(library, [producer], {
      combine: { separator: " / " },
    });

    expect(receivedArguments).toEqual({
      limit: 10,
      requiredCount: 0,
      separator: " / ",
    });
  });

  test("records each producer's previous tag values and omits no-op files", async () => {
    const library = {
      cachedAt: new Date(),
      items: [
        {
          path: "/music/song.mp3",
          status: "ok",
          tags: { title: ["Song"] },
        },
        {
          path: "/music/unchanged.mp3",
          status: "ok",
          tags: { title: ["Already tagged"] },
        },
      ],
      root: "/music",
    } as Library;
    const addRemix: Producer = {
      name: "add-remix",
      title: "Add Remix",
      version: "1.0.0",
      produce: async (snapshot) =>
        snapshot.items
          .filter(
            (item) => item.status === "ok" && item.path.endsWith("song.mp3"),
          )
          .map((item) => ({
            id: "add-remix-song",
            path: item.path,
            tags: { title: "Song (Remix)" },
            type: "tag-update" as const,
            producedBy: "add-remix",
          })),
    };
    const removeRemix: Producer = {
      name: "remove-remix",
      title: "Remove Remix",
      version: "1.0.0",
      produce: async (snapshot) =>
        snapshot.items
          .filter(
            (item) => item.status === "ok" && item.path.endsWith("song.mp3"),
          )
          .map((item) => ({
            id: "remove-remix-song",
            path: item.path,
            tags: { title: "Song" },
            type: "tag-update" as const,
            producedBy: "remove-remix",
          })),
    };
    const noOpProducer: Producer = {
      name: "no-op",
      title: "No Op",
      version: "1.0.0",
      produce: async () => [
        {
          id: "unchanged-title",
          path: "/music/unchanged.mp3",
          tags: { title: "Already tagged" },
          type: "tag-update",
          producedBy: "no-op",
        },
      ],
    };

    const result = await runProducerPipeline(library, [
      addRemix,
      removeRemix,
      noOpProducer,
    ]);

    expect(result.operations).toHaveLength(2);
    expect(result.operations.map((operation) => operation.metadata)).toEqual([
      {
        filePath: "/music/song.mp3",
        previousTags: { title: ["Song"] },
        producerName: "add-remix",
      },
      {
        filePath: "/music/song.mp3",
        previousTags: { title: ["Song (Remix)"] },
        producerName: "remove-remix",
      },
    ]);
  });

  test("omits no-op updates when multi-value tags are unchanged", async () => {
    const library = {
      cachedAt: new Date(),
      items: [
        {
          path: "/music/song.flac",
          status: "ok",
          tags: { artist: ["Artist One", "Artist Two"] },
        },
      ],
      root: "/music",
    } as Library;
    const producer: Producer = {
      name: "same-artists",
      title: "Same Artists",
      version: "1.0.0",
      produce: async () => [
        {
          id: "same-artists-song",
          path: "/music/song.flac",
          tags: { artist: ["Artist One", "Artist Two"] },
          type: "tag-update",
          producedBy: "same-artists",
        },
      ],
    };

    const result = await runProducerPipeline(library, [producer]);

    expect(result.operations).toEqual([]);
  });

  test("fails when a producer proposes a change that cannot be projected", async () => {
    const library = {
      cachedAt: new Date(),
      items: [],
      root: "/music",
    } as Library;
    const producer: Producer = {
      name: "invalid",
      title: "Invalid",
      version: "1.0.0",
      produce: async () => [
        {
          id: "missing",
          newPath: "/music/new.mp3",
          oldPath: "/music/missing.mp3",
          type: "rename",
          producedBy: "invalid",
        },
      ],
    };

    await expect(runProducerPipeline(library, [producer])).rejects.toThrow(
      "Rename source not found in preview",
    );
  });
});
