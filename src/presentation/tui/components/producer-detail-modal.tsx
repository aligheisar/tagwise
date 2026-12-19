import { useKeyboard } from "@opentui/react";
import { useEffect, useState } from "react";
import type {
  Producer,
  ProducerArgument,
  ProducerArgumentInputValues,
} from "#/types/producer";
import { Modal } from "@/components/ui/modal";
import { useApp } from "@/hooks/use-app";
import { useTheme } from "@/hooks/use-theme";

type ProducerDetailModalProps = {
  error?: string;
  onChange: (key: string, value: string | boolean) => void;
  onClose: () => void;
  producer: Producer;
  values: ProducerArgumentInputValues;
};

/** Tracks which multi-select options are currently checked. */
type MultiSelectState = Record<string, Set<string>>;

type TextArgument =
  | Extract<ProducerArgument, { type: "string" }>
  | Extract<ProducerArgument, { type: "number" }>;

type MultiSelectArgument = Extract<ProducerArgument, { type: "multi-select" }>;

/** Narrows arguments rendered by text inputs. */
function isTextArgument(argument: ProducerArgument): argument is TextArgument {
  return argument.type === "string" || argument.type === "number";
}

/** Narrows arguments rendered as multi-select checkboxes. */
function isMultiSelectArgument(
  argument: ProducerArgument,
): argument is MultiSelectArgument {
  return argument.type === "multi-select";
}

/** Displays producer metadata and editable argument controls. */
export function ProducerDetailModal({
  error,
  onChange,
  onClose,
  producer,
  values,
}: ProducerDetailModalProps) {
  const { colors } = useTheme();
  const argumentsList = producer.args ?? [];
  const [focusIndex, setFocusIndex] = useState(0);
  const { helpOpen, setHelpShortcutEnabled } = useApp();

  // Track checked options for each multi-select argument
  const [multiSelectStates, setMultiSelectStates] = useState<MultiSelectState>(
    () => {
      const initial: MultiSelectState = {};
      for (const arg of argumentsList) {
        if (isMultiSelectArgument(arg) && Array.isArray(arg.default)) {
          initial[arg.key] = new Set(arg.default as string[]);
        }
      }
      return initial;
    },
  );

  const focusedArgument = argumentsList[focusIndex];

  useEffect(() => {
    setHelpShortcutEnabled(
      helpOpen || !focusedArgument || !isTextArgument(focusedArgument),
    );
    return () => setHelpShortcutEnabled(true);
  }, [focusedArgument, helpOpen, setHelpShortcutEnabled]);

  useKeyboard((key) => {
    if (helpOpen) return;

    if (key.name === "return" || key.name === "enter") {
      onClose();
      return;
    }

    if (key.name === "tab" && argumentsList.length > 0) {
      setFocusIndex(
        (index) =>
          (index + (key.shift ? -1 : 1) + argumentsList.length) %
          argumentsList.length,
      );
      return;
    }

    const argument = argumentsList[focusIndex];
    if (argument?.type === "boolean" && key.name === "space") {
      onChange(argument.key, values[argument.key] !== true);
    } else if (
      argument?.type === "select" &&
      (key.name === "left" ||
        key.name === "right" ||
        key.name === "h" ||
        key.name === "l")
    ) {
      const options = argument.options;
      if (options.length === 0) return;
      const currentIndex = options.findIndex(
        (option) => option.value === values[argument.key],
      );
      const direction = key.name === "right" || key.name === "l" ? 1 : -1;
      const nextIndex =
        currentIndex < 0
          ? direction > 0
            ? 0
            : options.length - 1
          : (currentIndex + direction + options.length) % options.length;
      const nextOption = options[nextIndex];
      if (nextOption) onChange(argument.key, nextOption.value);
    } else if (argument?.type === "multi-select" && key.name === "space") {
      // Toggle the first unchecked option or check the last checked one
      const state = multiSelectStates[argument.key] ?? new Set();
      const nextValue =
        [...state].length > 0
          ? [...state][[...state].length - 1]
          : argument.options[0]?.value;
      if (!nextValue) return;

      const newState = new Set(state);
      if (newState.has(nextValue)) {
        newState.delete(nextValue);
      } else {
        newState.add(nextValue);
      }
      setMultiSelectStates((prev) => ({ ...prev, [argument.key]: newState }));
      onChange(argument.key, [...newState].join(", "));
    }
  });

  return (
    <box
      height="80%"
      left="10%"
      position="absolute"
      top="10%"
      width="80%"
      zIndex={50}
    >
      <Modal
        backgroundColor={colors.background}
        borderColor={colors.accent}
        closeHint="Tab: next | Space: toggle | h/l: select | Enter/Esc: close"
        height="100%"
        onClose={helpOpen ? undefined : onClose}
        open
        title={producer.title ?? producer.name}
        width="100%"
      >
        <box flexDirection="column" gap={1}>
          {producer.description && (
            <text fg={colors.muted}>{producer.description}</text>
          )}
          {argumentsList.length === 0 ? (
            <text fg={colors.muted}>
              This producer has no configurable arguments.
            </text>
          ) : (
            argumentsList.map((argument, index) => {
              const isFocused = index === focusIndex;
              const value = values[argument.key];
              return (
                <box flexDirection="column" gap={0} key={argument.key}>
                  <text fg={isFocused ? colors.accent : colors.foreground}>
                    {isFocused ? "› " : "  "}
                    {argument.title}
                    {argument.required === true &&
                      argument.default === undefined &&
                      " (required)"}
                  </text>
                  {argument.description && (
                    <text fg={colors.muted}>{`  ${argument.description}`}</text>
                  )}
                  {isTextArgument(argument) ? (
                    <box paddingX={2}>
                      <input
                        focused={isFocused}
                        onChange={(nextValue) =>
                          onChange(argument.key, nextValue)
                        }
                        placeholder={argument.type === "number" ? "0" : ""}
                        value={String(value ?? "")}
                        width="100%"
                      />
                    </box>
                  ) : argument.type === "boolean" ? (
                    <text fg={isFocused ? colors.accent : colors.foreground}>
                      {`  [${value === true ? "x" : " "}] ${value === true ? "Enabled" : "Disabled"}  (Space to toggle)`}
                    </text>
                  ) : isMultiSelectArgument(argument) ? (
                    <box flexDirection="column" gap={0} paddingX={2}>
                      {argument.options.map((option) => {
                        const isChecked = (
                          multiSelectStates[argument.key] ?? new Set()
                        ).has(option.value);
                        return (
                          <text
                            fg={isChecked ? colors.accent : colors.muted}
                            key={option.value}
                          >
                            {`  [${isChecked ? "x" : " "}] ${option.label}  `}
                          </text>
                        );
                      })}
                      <text fg={colors.muted}>
                        {`      (Space to toggle selections)`}
                      </text>
                      <input
                        focused={isFocused}
                        onChange={(nextValue) => {
                          onChange(argument.key, nextValue);
                          // Update internal state from user input
                          const parts = nextValue
                            .split(",")
                            .map((s) => s.trim())
                            .filter(Boolean);
                          setMultiSelectStates((prev) => ({
                            ...prev,
                            [argument.key]: new Set(parts),
                          }));
                        }}
                        placeholder="Custom separators (comma-separated)"
                        value={String(value ?? "")}
                        width="100%"
                      />
                      <text fg={colors.muted}> {`Enter custom values`}</text>
                    </box>
                  ) : (
                    <box flexDirection="row" gap={1}>
                      {argument.options.map((option) => (
                        <text
                          fg={
                            option.value === value
                              ? colors.accent
                              : colors.muted
                          }
                          key={option.value}
                        >
                          {option.value === value
                            ? `[${option.label}]`
                            : option.label}
                        </text>
                      ))}
                      {isFocused && <text fg={colors.muted}>← / →</text>}
                    </box>
                  )}
                </box>
              );
            })
          )}
          {error && <text fg={colors.error}>{error}</text>}
        </box>
      </Modal>
    </box>
  );
}
