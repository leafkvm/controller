import { keys } from "../keyboardMappings";

export function keyConstantName(name: string): string {
  const aliases: Record<string, string> = {
    AltGr: "RIGHT_ALT",
    AltLeft: "LEFT_ALT",
    AltRight: "RIGHT_ALT",
    Compose: "LEFT_META",
    ControlLeft: "LEFT_CTRL",
    ControlRight: "RIGHT_CTRL",
    MetaLeft: "LEFT_META",
    MetaRight: "RIGHT_META",
    ShiftLeft: "LEFT_SHIFT",
    ShiftRight: "RIGHT_SHIFT",
  };
  if (aliases[name]) return aliases[name];
  if (/^Key[A-Z]$/.test(name)) return name.slice(3);
  return name.replace(/([a-z])([A-Z])/g, "$1_$2").toUpperCase();
}

export const VISUAL_KEYS = [...new Set(Object.keys(keys).map(keyConstantName))];
const knownKeys = new Set(VISUAL_KEYS);

export type VisualMacroStep =
  | { action: "tap" | "press" | "release"; keys: string[] }
  | { action: "release_all" }
  | { action: "wait"; amount: number; unit: "ms" | "s" }
  | { action: "speed"; down: number; up: number }
  | { action: "print"; message: string }
  | { action: "comment"; text: string }
  | { action: "mouse_move_to" | "mouse_move_by" | "mouse_scroll"; x: number; y: number }
  | { action: "mouse_click" | "mouse_press" | "mouse_release"; buttons: number }
  | { action: "mouse_release_all" }
  | { action: "mouse_speed"; down: number; up: number }
  | { action: "repeat"; times: number; steps: VisualMacroStep[] };

const MAX_DEPTH = 32;
const MAX_NUMBER = 0xffffffff;

/** A deliberately closed grammar, never a best-effort extraction of commands.
 * Expressions, variables, functions and unknown tokens reject the whole script.
 * Original source stays in MacroForm until a visual edit is actually made. */
export function parseVisualMacro(source: string): VisualMacroStep[] | null {
  let offset = 0;
  const tokens: string[] = [];
  const token =
    /\/\/[^\r\n]*|\s+|"(?:[^"\\]|\\["\\nrt]|\\u[\da-fA-F]{4})*"|[A-Za-z_]\w*|\d+|::|\.\.=|\.\.|[()[\]{},;|-]/y;
  while (offset < source.length) {
    if (source.startsWith("/*", offset)) {
      const start = offset;
      offset += 2;
      let nesting = 1;
      while (offset < source.length && nesting) {
        if (source.startsWith("/*", offset)) {
          nesting++;
          offset += 2;
        } else if (source.startsWith("*/", offset)) {
          nesting--;
          offset += 2;
        } else offset++;
      }
      if (nesting) return null;
      tokens.push(source.slice(start, offset));
      continue;
    }
    token.lastIndex = offset;
    const match = token.exec(source);
    if (!match) return null;
    offset = token.lastIndex;
    if (!/^\s+$/.test(match[0])) tokens.push(match[0]);
  }
  let index = 0;
  const take = () => tokens[index++];
  const expect = (value: string) => {
    if (take() !== value) throw new Error("unsupported syntax");
  };
  const number = (signed = false, limit = MAX_NUMBER) => {
    const sign = signed && tokens[index] === "-" ? (take(), -1) : 1;
    const value = take();
    // Leading zero literals may have different semantics in future grammars.
    if (!/^(0|[1-9]\d*)$/.test(value ?? "")) throw new Error("not an integer literal");
    const result = sign * Number(value);
    if (!Number.isSafeInteger(result) || Math.abs(result) > limit)
      throw new Error("integer too large");
    return result;
  };
  const block = (depth: number): VisualMacroStep[] => {
    if (depth > MAX_DEPTH) throw new Error("too deeply nested");
    const steps: VisualMacroStep[] = [];
    while (index < tokens.length && tokens[index] !== "}") {
      const name = take();
      if (name.startsWith("//") || name.startsWith("/*")) {
        const text = (
          name.startsWith("//") ? name.slice(2).replace(/^ /, "") : name.slice(2, -2)
        ).replace(/\r\n?/g, "\n");
        const previous = steps[steps.length - 1];
        if (previous?.action === "comment") previous.text += `\n${text}`;
        else steps.push({ action: "comment", text });
        continue;
      }
      if (name === "for") {
        const variable = take();
        if (
          !/^[A-Za-z_]\w*$/.test(variable ?? "") ||
          /^(for|in|let|const|if|else|while|loop|fn|return|break|continue|true|false|this)$/.test(
            variable,
          )
        ) {
          throw new Error("not a loop variable");
        }
        expect("in");
        const start = number(true, Number.MAX_SAFE_INTEGER);
        const operator = take();
        if (operator !== ".." && operator !== "..=") throw new Error("unsupported range");
        const end = number(true, Number.MAX_SAFE_INTEGER);
        const times = Math.max(0, end - start + (operator === "..=" ? 1 : 0));
        if (!Number.isSafeInteger(times)) throw new Error("range too large");
        expect("{");
        const children = block(depth + 1);
        expect("}");
        if (tokens[index] === ";") take();
        steps.push({ action: "repeat", times, steps: children });
        continue;
      }
      if (name === "keyboard") {
        expect("::");
        const command = take();
        expect("(");
        if (command === "release_all") {
          steps.push({ action: "release_all" });
        } else if (command === "set_tap_speed") {
          const down = number();
          expect(",");
          const up = number();
          steps.push({ action: "speed", down, up });
        } else if (command === "tap" || command === "press" || command === "release") {
          expect("[");
          const selected: string[] = [];
          while (tokens[index] !== "]") {
            expect("Key");
            expect("::");
            const key = take();
            if (!knownKeys.has(key)) throw new Error("unknown key");
            selected.push(key);
            if (tokens[index] !== ",") break;
            take();
          }
          expect("]");
          steps.push({ action: command, keys: selected });
        } else throw new Error("unsupported keyboard call");
      } else if (name === "mouse") {
        expect("::");
        const command = take();
        expect("(");
        if (command === "release_all") {
          steps.push({ action: "mouse_release_all" });
        } else if (command === "set_click_speed") {
          const down = number();
          expect(",");
          const up = number();
          steps.push({ action: "mouse_speed", down, up });
        } else if (command === "move_to" || command === "move_by" || command === "scroll") {
          const x = number(true, Number.MAX_SAFE_INTEGER);
          expect(",");
          const y = number(true, Number.MAX_SAFE_INTEGER);
          steps.push({ action: `mouse_${command}`, x, y });
        } else if (command === "click" || command === "press" || command === "release") {
          const mask = (depth = 0): number => {
            if (depth > MAX_DEPTH) throw new Error("mouse expression too deeply nested");
            const atom = (): number => {
              if (tokens[index] === "(") {
                take();
                const value = mask(depth + 1);
                expect(")");
                return value;
              }
              if (tokens[index] === "Mouse") {
                take();
                expect("::");
                const button = take();
                if (button === "LEFT") return 1;
                if (button === "RIGHT") return 2;
                if (button === "MIDDLE") return 4;
                throw new Error("unsupported mouse button");
              }
              return number(false, 7);
            };
            let value = atom();
            while (tokens[index] === "|") {
              take();
              value |= atom();
            }
            return value;
          };
          let buttons = 0;
          if (tokens[index] === "[") {
            take();
            while (tokens[index] !== "]") {
              const value = mask();
              if (value !== 1 && value !== 2 && value !== 4) {
                throw new Error("unsupported mouse button");
              }
              buttons |= value;
              if (tokens[index] !== ",") break;
              take();
            }
            expect("]");
          } else {
            buttons = mask(); // Existing scalar/bit-mask scripts remain editable.
          }
          if (!buttons) throw new Error("select a mouse button");
          steps.push({ action: `mouse_${command}`, buttons });
        } else throw new Error("unsupported mouse call");
      } else if (name === "wait_ms" || name === "wait_s") {
        expect("(");
        steps.push({ action: "wait", amount: number(), unit: name === "wait_ms" ? "ms" : "s" });
      } else if (name === "print") {
        expect("(");
        const value = take();
        if (!value?.startsWith('"')) throw new Error("not a string literal");
        // Rhai interpolates backtick strings; plain quoted strings are literal.
        steps.push({ action: "print", message: JSON.parse(value) as string });
      } else throw new Error("unsupported statement");
      expect(")");
      expect(";");
    }
    return steps;
  };
  try {
    const steps = block(0);
    return index === tokens.length ? steps : null;
  } catch {
    return null;
  }
}

/** Generate only the supported subset; unique unused loop names also work for
 * nested repeats. No source from text mode is interpolated as executable code. */
export function generateVisualMacro(steps: VisualMacroStep[]): string {
  let loop = 0;
  const emit = (items: VisualMacroStep[], depth: number): string => {
    if (depth > MAX_DEPTH) throw new Error("too deeply nested");
    return items
      .map(step => {
        const indent = "    ".repeat(depth);
        let statement: string;
        switch (step.action) {
          case "tap":
          case "press":
          case "release":
            statement = `keyboard::${step.action}([${step.keys.map(key => `Key::${key}`).join(", ")}]);`;
            break;
          case "release_all":
            statement = "keyboard::release_all();";
            break;
          case "wait":
            statement = `wait_${step.unit}(${step.amount});`;
            break;
          case "speed":
            statement = `keyboard::set_tap_speed(${step.down}, ${step.up});`;
            break;
          case "mouse_move_to":
          case "mouse_move_by":
          case "mouse_scroll":
            statement = `mouse::${step.action.slice(6)}(${step.x}, ${step.y});`;
            break;
          case "mouse_click":
          case "mouse_press":
          case "mouse_release": {
            const buttons = [
              ["LEFT", 1],
              ["RIGHT", 2],
              ["MIDDLE", 4],
            ] as const;
            const value = buttons
              .filter(([, mask]) => step.buttons & mask)
              .map(([name]) => `Mouse::${name}`)
              .join(", ");
            statement = `mouse::${step.action.slice(6)}([${value}]);`;
            break;
          }
          case "mouse_release_all":
            statement = "mouse::release_all();";
            break;
          case "mouse_speed":
            statement = `mouse::set_click_speed(${step.down}, ${step.up});`;
            break;
          case "comment":
            // Emit each line as a comment, so edited text cannot become code.
            return step.text
              .split(/\r\n?|\n/)
              .map(line => `${indent}// ${line}\n`)
              .join("");
          case "print":
            // JSON escapes such as \\b/\\f are not supported Rhai string escapes.
            statement = `print(${JSON.stringify(step.message).replace(
              /\\(?:["\\bfnrt]|u[\da-fA-F]{4})/g,
              escape => {
                if (escape === "\\b") return "\\u0008";
                if (escape === "\\f") return "\\u000c";
                return escape;
              },
            )});`;
            break;
          case "repeat": {
            const variable = `__repeat${loop++}`;
            return `${indent}for ${variable} in 0..${step.times} {\n${emit(step.steps, depth + 1)}${indent}}\n`;
          }
        }
        return `${indent}${statement}\n`;
      })
      .join("");
  };
  return emit(steps, 0);
}

/** Numeric controls must satisfy the same bounds as the input runtime. */
export function isVisualMacroValid(steps: VisualMacroStep[]): boolean {
  const integer = (value: number, min = 0, max = MAX_NUMBER) =>
    Number.isSafeInteger(value) && value >= min && value <= max;
  return steps.every(step => {
    switch (step.action) {
      case "mouse_move_to":
        return integer(step.x, 0, 32767) && integer(step.y, 0, 32767);
      case "mouse_move_by":
      case "mouse_scroll":
        return integer(step.x, -127, 127) && integer(step.y, -127, 127);
      case "mouse_click":
      case "mouse_press":
      case "mouse_release":
        return integer(step.buttons, 1, 7);
      case "speed":
      case "mouse_speed":
        return integer(step.down) && integer(step.up);
      case "wait":
        return integer(step.amount);
      case "repeat":
        return integer(step.times, 0, Number.MAX_SAFE_INTEGER) && isVisualMacroValid(step.steps);
      default:
        return true;
    }
  });
}
