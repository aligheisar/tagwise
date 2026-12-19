import type {
  Producer,
  ProducerArgument,
  ProducerArguments,
} from "#/types/producer";

/** Resolves argument defaults and placeholders for required producer arguments. */
function getDefaultProducerArguments(
  definitions: readonly ProducerArgument[] = [],
): ProducerArguments {
  const entries: [string, string | number | boolean | string[]][] = [];
  for (const argument of definitions) {
    if (argument.default !== undefined) {
      entries.push([argument.key, argument.default]);
      continue;
    }
    if (argument.required) {
      entries.push([argument.key, argument.type === "number" ? 0 : ""]);
    }
  }
  return Object.fromEntries(entries) as ProducerArguments;
}

/** Returns the defaults declared by a producer, including required placeholders. */
function getProducerArgumentDefaults(producer: Producer): ProducerArguments {
  return getDefaultProducerArguments(producer.args);
}

export { getDefaultProducerArguments, getProducerArgumentDefaults };
