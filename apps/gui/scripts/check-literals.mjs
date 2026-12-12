/**
 * Fails if a component stylesheet hard-codes a colour.
 *
 * tokens.css is the only file allowed to contain literal colour values. A
 * literal anywhere else is a value that cannot be themed and cannot be changed
 * in one place — the exact problem the token system exists to prevent, and one
 * that is invisible in review until a theme is added and half the app ignores
 * it.
 */

import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const STYLES = "src/styles";
const ALLOWED = new Set(["tokens.css"]);

// Hex colours, and the functional colour notations. `rgb(... / ...)` inside
// tokens.css is fine; anywhere else it is a literal.
const PATTERNS = [
  /#[0-9a-fA-F]{3,8}\b/g,
  /\brgba?\(/g,
  /\bhsla?\(/g,
  /\boklch\(/g,
];

let failures = 0;

for (const name of readdirSync(STYLES)) {
  if (!name.endsWith(".css") || ALLOWED.has(name)) continue;
  const path = join(STYLES, name);
  const lines = readFileSync(path, "utf8").split("\n");
  lines.forEach((line, i) => {
    // `rgb(0 0 0 / 0.55)` for a scrim is a shadow, not a themed surface; allow
    // it only where it is explicitly marked. Nothing is marked today.
    for (const re of PATTERNS) {
      re.lastIndex = 0;
      const m = re.exec(line);
      if (m) {
        console.error(`${path}:${i + 1}: literal colour ${m[0]} — use a token from tokens.css`);
        failures++;
        break;
      }
    }
  });
}

if (failures > 0) {
  console.error(`\nFAIL: ${failures} literal colour(s) outside tokens.css`);
  process.exit(1);
}
console.log("ok: no literal colours outside tokens.css");
