import type {
  Producer,
  ProducerArgumentInputValues,
  ProducerArguments,
} from "#/types/producer";

/** Builds editable form values from a producer's declared defaults. */
function toProducerArgumentInputValues(
  producer: Producer,
): ProducerArgumentInputValues {
  const entries = (producer.args ?? []).flatMap((argument) => {
    if (argument.default === undefined) return [];
    if (argument.type === "multi-select") {
      // Store as comma-separated string for input field
      return [[argument.key, (argument.default as string[]).join(", ")]];
    }
    if (typeof argument.default === "boolean") {
      return [[argument.key, argument.default]];
    }
    return [[argument.key, String(argument.default)]];
  });
  return Object.fromEntries(entries);
}

/** Validates form values and converts them to producer argument values. */
function resolveProducerArgumentValues(
  producer: Producer,
  values: ProducerArgumentInputValues,
): ProducerArguments {
  const resolved: Record<string, string | number | boolean | string[]> = {};
  for (const argument of producer.args ?? []) {
    const inputValue = values[argument.key];
    const defaultValue =
      argument.type === "multi-select"
        ? argument.default
          ? (argument.default as string[]).join(", ")
          : undefined
        : typeof argument.default === "boolean"
          ? argument.default
          : argument.default === undefined
            ? undefined
            : String(argument.default);
    const isBlankNumber =
      argument.type === "number" &&
      typeof inputValue === "string" &&
      inputValue.trim() === "";
    const value =
      inputValue == null || isBlankNumber ? defaultValue : inputValue;
    const isRequired =
      argument.required === true && argument.default === undefined;

    // Handle multi-select specially
    if (argument.type === "multi-select") {
      let rawValue: string[];
      if (value === undefined || value === "") {
        rawValue = argument.default ? (argument.default as string[]) : [];
      } else if (typeof value === "string") {
        rawValue = value
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);
      } else {
        rawValue = [];
      }

      // Validate each selection against options
      const validValues = new Set(argument.options.map((o) => o.value));
      const invalidSelections = rawValue.filter((v) => !validValues.has(v));
      if (invalidSelections.length > 0) {
        throw new Error(
          `Invalid separator(s) for "${argument.title}": ${invalidSelections.join(", ")}`,
        );
      }

      resolved[argument.key] = rawValue;
      continue;
    }

    if (
      isRequired &&
      (value === undefined ||
        (typeof value === "string" && value.trim() === ""))
    ) {
      throw new Error(`"${argument.title}" is required`);
    }

    if (
      argument.type !== "boolean" &&
      (value === undefined || value === "") &&
      argument.default === undefined
    ) {
      continue;
    }

    if (argument.type === "number") {
      const number = Number(value);
      if (typeof value !== "string" || !Number.isFinite(number)) {
        throw new Error(`"${argument.title}" must be a valid number`);
      }
      resolved[argument.key] = number;
      continue;
    }
    if (argument.type === "boolean") {
      resolved[argument.key] = value === true;
      continue;
    }
    if (
      argument.type === "select" &&
      typeof value === "string" &&
      !argument.options.some((option) => option.value === value)
    ) {
      throw new Error(`Choose a valid option for "${argument.title}"`);
    }
    resolved[argument.key] = value ?? "";
  }
  return resolved as ProducerArguments;
}

export { resolveProducerArgumentValues, toProducerArgumentInputValues };
