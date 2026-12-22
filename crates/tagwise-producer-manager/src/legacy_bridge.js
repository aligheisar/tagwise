import path from "node:path";
import { pathToFileURL } from "node:url";

const emit = console.log.bind(console);
console.log = console.info = console.debug = (...values) => console.error(...values);

const tagAliases = new Map([
  ["albumArtist", "album_artist"],
  ["trackNumber", "track"],
  ["discNumber", "disc"],
]);
const rustKey = (key) => (key === "year" ? "date" : tagAliases.get(key)) ?? key.replace(/[A-Z]/g, (c) => "_" + c.toLowerCase());
const bunKey = (key) => {
  for (const [legacy, rust] of tagAliases) if (rust === key) return legacy;
  return key.replace(/_([a-z])/g, (_, c) => c.toUpperCase());
};

function describeArgument(argument) {
  const { key: name, type, options, default: initial } = argument;
  let kind;
  let valueType;
  switch (type) {
    case "number":
    case "boolean":
      kind = { type };
      valueType = type;
      break;
    case "string":
    case "select":
      kind = { type: "string", choices: type === "select" ? options.map(({ value }) => value) : null };
      valueType = "string";
      break;
    case "multi-select":
      kind = { type: "multi_select", choices: options.map(({ value }) => value) };
      valueType = "multi_select";
      break;
    default:
      throw new Error(`Unsupported argument type ${type}`);
  }
  return {
    name,
    description: argument.description ?? argument.title ?? "",
    required: argument.required ?? false,
    kind,
    value: initial === undefined ? null : { type: valueType, value: initial },
  };
}

function translate(operation, ids, root) {
  const targetPath = operation.type === "rename" ? operation.oldPath : operation.path;
  if (typeof targetPath !== "string") {
    throw new Error(`Unsupported Bun operation ${operation.type}`);
  }
  const id = ids.get(path.resolve(root, targetPath));
  if (id === undefined) throw new Error(`Proposal refers to a file outside the snapshot: ${targetPath}`);
  const target = { type: "file", id };
  if (operation.type === "tag-update") {
    const tags = Object.fromEntries(Object.entries(operation.tags).map(([field, value]) => [
      rustKey(field), (Array.isArray(value) ? value : [value]).map(String),
    ]));
    return { target, kind: { type: "update_tags", tags } };
  }
  if (operation.type === "rename") {
    const destination = path.relative(root, path.resolve(root, operation.newPath));
    const type = path.dirname(path.resolve(root, targetPath)) === path.dirname(path.resolve(root, operation.newPath))
      ? "rename_file" : "move_file";
    return { target, kind: { type, destination } };
  }
  throw new Error(`Unsupported Bun operation ${operation.type}`);
}

async function respond() {
  const { payload } = JSON.parse(await Bun.stdin.text());
  const { default: producer } = await import(pathToFileURL(process.argv[1]).href);
  if (!producer || typeof producer.name !== "string" || typeof producer.produce !== "function") {
    throw new Error("Expected a default export with a name and a produce() function");
  }
  if (payload.type === "describe") {
    return { type: "metadata", metadata: {
      id: producer.name,
      name: producer.name,
      title: producer.title ?? producer.name,
      description: producer.description ?? "",
      version: producer.version ?? "1.0.0",
      tags: [],
      arguments: (producer.args ?? []).map(describeArgument),
    } };
  }
  const root = process.env.TAGWISE_LEGACY_LIBRARY_ROOT;
  const ids = new Map();
  const items = payload.library.files.map((file) => {
    const absolute = path.resolve(root, file.path);
    ids.set(absolute, file.id);
    const tags = Object.fromEntries(Object.entries(file.tags).map(([field, value]) => [bunKey(field), value]));
    for (const [field, values] of [["track", file.tags.track], ["discNumber", file.tags.disc], ["year", file.tags.date]]) {
      const number = Number.parseInt(values?.[0], 10);
      if (Number.isFinite(number)) tags[field] = number;
    }
    return { path: absolute, tags, status: "ok" };
  });
  const args = Object.fromEntries(Object.entries(payload.arguments).map(([name, argument]) => [name, argument.value]));
  const operations = await producer.produce({ root, items, cachedAt: new Date() }, args);
  if (!Array.isArray(operations)) throw new Error("produce() must return an array");
  return { type: "output", output: { proposals: operations.map((op) => translate(op, ids, root)), diagnostics: [] } };
}

try {
  emit(JSON.stringify({ protocol_version: 1, payload: await respond() }));
} catch (error) {
  emit(JSON.stringify({ protocol_version: 1, payload: { type: "error", message: String(error) } }));
}
